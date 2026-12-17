
use super::super::cfg::{CfgPlan, Region, Terminator};
use super::super::lower::LoweringCtx;
use super::super::ops::*;
use super::super::SpirvError;
use crate::spirv::indexed_abi::{
    TOP_LEVEL_HASH_MUL, TOP_LEVEL_HASH_SHIFT_IN, TOP_LEVEL_HASH_SHIFT_OUT, TOP_LEVEL_KEY_ELEMENT_BITS, TOP_LEVEL_PROBE, TOP_LEVEL_ROWS,
};
use crate::spirv::TopLevel;
use super::*;

impl<'a> LoweringCtx<'a> {
    fn rq_enable_ray_query(&mut self) {
        self.b.add_capability(CAP_RAY_QUERY_KHR);
        self.b.add_extension("SPV_KHR_ray_query");
    }

    fn rq_enable_position_fetch(&mut self) {
        self.rq_enable_ray_query();
        self.b.add_capability(CAP_RAY_QUERY_POSITION_FETCH_KHR);
        self.b.add_extension("SPV_KHR_ray_tracing_position_fetch");
    }

    fn rq_var(&mut self, qidx: usize) -> u32 {
        if self.rq_vars.len() <= qidx {
            self.rq_vars.resize(qidx + 1, None);
        }
        if let Some(id) = self.rq_vars[qidx] {
            return id;
        }
        self.rq_enable_ray_query();
        let rq_ty = self.b.ty_ray_query();
        let var = self.b.local_var(rq_ty);
        self.rq_vars[qidx] = Some(var);
        var
    }

    fn rq_inited_var(&mut self, qidx: usize) -> u32 {
        if self.rq_inited_vars.len() <= qidx {
            self.rq_inited_vars.resize(qidx + 1, None);
        }
        if let Some(id) = self.rq_inited_vars[qidx] {
            return id;
        }
        let bool_ty = self.b.ty_bool();
        let c_false = self.b.const_bool(false);
        let var = self.b.local_var_init(bool_ty, c_false);
        self.rq_inited_vars[qidx] = Some(var);
        var
    }

    fn rq_merge_sel_var(&mut self, midx: usize) -> u32 {
        if self.rq_merge_sel_vars.len() <= midx {
            self.rq_merge_sel_vars.resize(midx + 1, None);
        }
        if let Some(id) = self.rq_merge_sel_vars[midx] {
            return id;
        }
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let var = self.b.local_var_init(u32_ty, zero);
        self.rq_merge_sel_vars[midx] = Some(var);
        var
    }

    fn rq_read_reg(&mut self, reg: Reg) -> u32 {
        match reg {
            Reg::S(c) => self.read_sgpr(c),
            Reg::V(r) => self.read_vgpr(r),
            Reg::Scc => {
                let b = self.read_scc();
                let u32_ty = self.b.ty_u32();
                let c1 = self.b.const_u32(1);
                let c0 = self.b.const_u32(0);
                self.b.select(u32_ty, b, c1, c0)
            }
        }
    }

    fn rq_write_reg_raw(&mut self, reg: Reg, val: u32) {
        match reg {
            Reg::S(c) => self.write_sgpr(c, val),
            Reg::V(r) => self.write_vgpr_raw(r, val),
            Reg::Scc => {
                let bool_ty = self.b.ty_bool();
                let c0 = self.b.const_u32(0);
                let nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[val, c0]);
                self.write_scc(nz);
            }
        }
    }

    fn rq_read_input(&mut self, src: InputSrc) -> u32 {
        match src {
            InputSrc::Reg(r) => self.rq_read_reg(r),
            InputSrc::Const(k) => self.b.const_u32(k),
        }
    }

    fn rq_wave_ballot(&mut self, pred_bool: u32) -> Result<(u32, u32), SpirvError> {
        if self.w64.active() {
            return Ok(self.w64_ballot(pred_bool));
        }
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let u32_ty = self.b.ty_u32();
        let uvec4_ty = self.b.ty_uvec4();
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let ballot = self
            .b
            .emit_res(OP_GROUP_NON_UNIFORM_BALLOT, uvec4_ty, &[scope, pred_bool]);
        let lo = self.b.composite_extract(u32_ty, ballot, 0);
        let hi = if self.wave64 {
            self.b.composite_extract(u32_ty, ballot, 1)
        } else {
            self.b.const_u32(0)
        };
        Ok((lo, hi))
    }

    fn rq_top_level_row(&mut self, console_va: u32) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c_false = self.b.const_bool(false);
        let probe = self.b.const_u32(TOP_LEVEL_PROBE);
        let mask = self.b.const_u32(TOP_LEVEL_ROWS - 1);
        let zero64 = self.b.const_u64(0);
        let keys = self.b.indexed_top_level_keys_var();
        let key_ptr_ty = self.b.ty_ptr(SC_STORAGE_BUFFER, u64_ty);

        let shift_in = self.b.const_u32(TOP_LEVEL_HASH_SHIFT_IN);
        let shift_out = self.b.const_u32(TOP_LEVEL_HASH_SHIFT_OUT);
        let mul = self.b.const_u64(TOP_LEVEL_HASH_MUL);
        let high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[console_va, shift_in]);
        let mixed = self.b.emit_res(OP_I_MUL, u64_ty, &[high, mul]);
        let home64 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[mixed, shift_out]);
        let home = self.b.emit_res(OP_U_CONVERT, u32_ty, &[home64]);

        let row_var = self.b.temp_var(u32_ty, c0);
        let found_var = self.b.temp_var(bool_ty, c_false);
        let k_var = self.b.temp_var(u32_ty, c0);
        let present = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[high, zero64]);
        let element_bits = self.b.const_u32(TOP_LEVEL_KEY_ELEMENT_BITS);
        let element_mask = self.b.const_u64((1u64 << TOP_LEVEL_KEY_ELEMENT_BITS) - 1);

        let hdr = self.b.alloc_id();
        let check = self.b.alloc_id();
        let body = self.b.alloc_id();
        let cont = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.branch(hdr);
        self.b.label(hdr);
        self.b.loop_merge(merge, cont);
        self.b.branch(check);
        self.b.label(check);
        let k = self.b.load(u32_ty, k_var);
        let in_range = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[k, probe]);
        let found = self.b.load(bool_ty, found_var);
        let not_found = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[found]);
        let go = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[in_range, not_found]);
        let go = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[go, present]);
        self.b.branch_cond(go, body, merge);
        self.b.label(body);
        let at = self.b.emit_res(OP_I_ADD, u32_ty, &[home, k]);
        let at = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[at, mask]);
        let key_ptr = self.b.access_chain(key_ptr_ty, keys, &[c0, at]);
        let key = self.b.load(u64_ty, key_ptr);
        let key_high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[key, element_bits]);
        let hit = self.b.emit_res(OP_I_EQUAL, bool_ty, &[key_high, high]);
        let element64 = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[key, element_mask]);
        let element = self.b.emit_res(OP_U_CONVERT, u32_ty, &[element64]);
        let row_now = self.b.load(u32_ty, row_var);
        let row_next = self.b.select(u32_ty, hit, element, row_now);
        self.b.store(row_var, row_next);
        self.b.store(found_var, hit);
        self.b.branch(cont);
        self.b.label(cont);
        let k = self.b.load(u32_ty, k_var);
        let next = self.b.emit_res(OP_I_ADD, u32_ty, &[k, c1]);
        self.b.store(k_var, next);
        self.b.branch(hdr);
        self.b.label(merge);
        self.invalidate_cache();
        let row = self.b.load(u32_ty, row_var);
        let found = self.b.load(bool_ty, found_var);
        (row, found)
    }

    fn rq_top_level_structure(&mut self, host_tlas_bda: u32, row: Option<u32>) -> u32 {
        let accel_ty = self.b.ty_accel_struct();
        let Some(row) = row else {
            return self.b.emit_res(
                OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR,
                accel_ty,
                &[host_tlas_bda],
            );
        };
        let u32_ty = self.b.ty_u32();
        self.b.add_capability(CAP_SHADER_NON_UNIFORM);
        let array = self.b.indexed_top_levels_var();
        let idx = self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[row]);
        self.b.decorate(idx, DEC_NON_UNIFORM, &[]);
        let ptr_ty = self.b.ty_ptr(SC_UNIFORM_CONSTANT, accel_ty);
        let ptr = self.b.access_chain(ptr_ty, array, &[idx]);
        self.b.decorate(ptr, DEC_NON_UNIFORM, &[]);
        let accel = self.b.load(accel_ty, ptr);
        self.b.decorate(accel, DEC_NON_UNIFORM, &[]);
        accel
    }

    pub(crate) fn emit_ray_query(&mut self, qidx: usize) -> Result<(), SpirvError> {
        self.rq_enable_ray_query();
        let q = self.rq.query_list[qidx].clone();
        let rq_var = self.rq_var(qidx);

        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let f32_ty = self.b.ty_f32();
        let vec2_ty = self.b.ty_vec(f32_ty, 2);
        let vec3_ty = self.b.ty_vec(f32_ty, 3);
        let bool_ty = self.b.ty_bool();
        self.b.ty_accel_struct();

        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c_false = self.b.const_bool(false);
        let c_true = self.b.const_bool(true);

        // 1. Compute 48-bit console TLAS VA with GFX10 V# stride/flags masked off:
        //    `((u64(base_lo) | (u64(base_hi & 0xFF) << 32)) << 8)`.
        let base_lo = self.rq_read_input(q.tlas.base_lo);
        let base_hi_raw = self.rq_read_input(q.tlas.base_hi);
        let c_ff = self.b.const_u32(0xFF);
        let base_hi = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[base_hi_raw, c_ff]);
        let shifted_va = self.pack_u64(base_lo, base_hi);
        let c8_64 = self.b.const_u64(8);
        let console_tlas_va = self
            .b
            .emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[shifted_va, c8_64]);

        let ox_u = self.rq_read_input(q.origin_srcs[0]);
        let oy_u = self.rq_read_input(q.origin_srcs[1]);
        let oz_u = self.rq_read_input(q.origin_srcs[2]);
        let ox = self.b.bitcast(f32_ty, ox_u);
        let oy = self.b.bitcast(f32_ty, oy_u);
        let oz = self.b.bitcast(f32_ty, oz_u);
        let origin_vec = self.b.composite_construct(vec3_ty, &[ox, oy, oz]);

        let dx_u = self.rq_read_input(q.dir_srcs[0]);
        let dy_u = self.rq_read_input(q.dir_srcs[1]);
        let dz_u = self.rq_read_input(q.dir_srcs[2]);
        let dx = self.b.bitcast(f32_ty, dx_u);
        let dy = self.b.bitcast(f32_ty, dy_u);
        let dz = self.b.bitcast(f32_ty, dz_u);
        let dir_vec = self.b.composite_construct(vec3_ty, &[dx, dy, dz]);

        let tmax_u32 = self.rq_read_input(q.tmax_src);
        let tmax_f32 = self.b.bitcast(f32_ty, tmax_u32);
        let tmin_f32 = match q.tmin {
            TMin::Zero => self.b.const_f32(0.0),
            TMin::Reg(r) => {
                let u = self.rq_read_reg(r);
                self.b.bitcast(f32_ty, u)
            }
        };

        let cull_mask = match q.instance_mask {
            InstanceMask::Const(m) => self.b.const_u32(u32::from(m)),
            InstanceMask::Reg(r) => {
                let raw = self.rq_read_reg(r);
                self.b.emit_res(OP_BITWISE_AND, u32_ty, &[raw, c_ff])
            }
            InstanceMask::RegShr24(r) => {
                let raw = self.rq_read_reg(r);
                let c24 = self.b.const_u32(24);
                let shr = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[raw, c24]);
                self.b.emit_res(OP_BITWISE_AND, u32_ty, &[shr, c_ff])
            }
        };

        let const_flags = self.b.const_u32(q.const_ray_flags);
        let ray_flags = if let Some(df_reg) = q.dyn_ray_flags {
            let mut dyn_mask: u32 = 0xF7;
            if (q.const_ray_flags & ray_flag::FORCE_OPAQUE) != 0 {
                dyn_mask &= !ray_flag::FORCE_NON_OPAQUE;
            }
            if (q.const_ray_flags & ray_flag::FORCE_NON_OPAQUE) != 0 {
                dyn_mask &= !ray_flag::FORCE_OPAQUE;
            }
            if (q.const_ray_flags & ray_flag::CULL_BACK_FACING_TRIANGLES) != 0 {
                dyn_mask &= !ray_flag::CULL_FRONT_FACING_TRIANGLES;
            }
            if (q.const_ray_flags & ray_flag::CULL_FRONT_FACING_TRIANGLES) != 0 {
                dyn_mask &= !ray_flag::CULL_BACK_FACING_TRIANGLES;
            }
            if (q.const_ray_flags & ray_flag::CULL_OPAQUE) != 0 {
                dyn_mask &= !ray_flag::CULL_NON_OPAQUE;
            }
            if (q.const_ray_flags & ray_flag::CULL_NON_OPAQUE) != 0 {
                dyn_mask &= !ray_flag::CULL_OPAQUE;
            }
            let dyn_raw = self.rq_read_reg(df_reg);
            let mask_flags = self.b.const_u32(dyn_mask);
            let dyn_masked = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[dyn_raw, mask_flags]);
            self.b.emit_res(OP_BITWISE_OR, u32_ty, &[const_flags, dyn_masked])
        } else {
            const_flags
        };

        let mut lane_active = self.exec_active();
        if let Some(sr) = q.active_mask_sgpr {
            let m_lo = self.read_sgpr(sr);
            let m_hi = if self.wave64 {
                self.read_sgpr(sr.saturating_add(1))
            } else {
                c0
            };
            let m_bit = self.lane_bit_from_mask(m_lo, m_hi);
            lane_active = self
                .b
                .emit_res(OP_LOGICAL_AND, bool_ty, &[lane_active, m_bit]);
        }

        let (host_tlas_bda, has_valid_tlas, slot_row) = if self.opts.target.top_level == TopLevel::Slot
        {
            let (row, found) = self.rq_top_level_row(console_tlas_va);
            (console_tlas_va, found, Some(row))
        } else {
            let (bda, valid) = self.title_va_checked(console_tlas_va, 256);
            (bda, valid, None)
        };
        if let Some(counter_va) = self.opts.rq_null_tlas_counter {
            let not_valid = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[has_valid_tlas]);
            let null_active = self
                .b
                .emit_res(OP_LOGICAL_AND, bool_ty, &[lane_active, not_valid]);
            let cnt_lbl = self.b.alloc_id();
            let after_cnt = self.b.alloc_id();
            self.b.selection_merge(after_cnt);
            self.b.branch_cond(null_active, cnt_lbl, after_cnt);
            self.b.label(cnt_lbl);
            let at = self.b.const_u64(counter_va);
            let word = self.title_word(at);
            let scope = self.b.const_u32(SCOPE_DEVICE);
            let order = self.b.const_u32(MEM_SEM_NONE);
            self.b.emit_res(OP_ATOMIC_I_ADD, u32_ty, &[word, scope, order, c1]);
            self.b.branch(after_cnt);
            self.b.label(after_cnt);
            self.invalidate_cache();
        }
        let can_trace = self
            .b
            .emit_res(OP_LOGICAL_AND, bool_ty, &[lane_active, has_valid_tlas]);

        let rq_inited_var = self.rq_inited_var(qidx);
        let prev_inited = self.b.load(bool_ty, rq_inited_var);
        let next_inited = self
            .b
            .select(bool_ty, lane_active, has_valid_tlas, prev_inited);
        self.b.store(rq_inited_var, next_inited);
        let lane_active_var = self.b.local_var_init(bool_ty, c_false);
        self.b.store(lane_active_var, lane_active);
        let valid_tlas_var = self.b.local_var_init(bool_ty, c_false);
        self.b.store(valid_tlas_var, has_valid_tlas);
        let tmax_in_var = self.b.local_var_init(u32_ty, c0);
        self.b.store(tmax_in_var, tmax_u32);

        let mut acc_vars: Vec<u32> = Vec::with_capacity(q.accumulators.len());
        for acc in &q.accumulators {
            let init_v = self.rq_read_reg(acc.header_reg);
            let var = self.b.local_var_init(u32_ty, c0);
            self.b.store(var, init_v);
            acc_vars.push(var);
        }

        if let Some(cb) = &q.callback {
            let saved_exec_lo_var = self.b.local_var_init(u32_ty, c0);
            let exec_lo_orig = self.read_sgpr(126);
            self.b.store(saved_exec_lo_var, exec_lo_orig);
            let saved_exec_hi_var = if self.wave64 {
                let v = self.b.local_var_init(u32_ty, c0);
                let exec_hi_orig = self.read_sgpr(127);
                self.b.store(v, exec_hi_orig);
                Some(v)
            } else {
                None
            };

            let mut inv_vars: Vec<(Reg, u32)> = Vec::with_capacity(cb.saved_invariants.len());
            for &r in &cb.saved_invariants {
                let val = self.rq_read_reg(r);
                let var = self.b.local_var_init(u32_ty, c0);
                self.b.store(var, val);
                inv_vars.push((r, var));
            }
            let mut fwd_vars: Vec<(Reg, u32)> = Vec::with_capacity(cb.forwarded_regs.len());
            for &(dst_r, src_r) in &cb.forwarded_regs {
                let val = self.rq_read_reg(src_r);
                let var = self.b.local_var_init(u32_ty, c0);
                self.b.store(var, val);
                fwd_vars.push((dst_r, var));
            }

            let init_lbl = self.b.alloc_id();
            let after_init = self.b.alloc_id();
            self.b.selection_merge(after_init);
            self.b.branch_cond(can_trace, init_lbl, after_init);
            self.b.label(init_lbl);
            let accel = self.rq_top_level_structure(host_tlas_bda, slot_row);
            self.b.emit(
                OP_RAY_QUERY_INITIALIZE_KHR,
                &[
                    rq_var, accel, ray_flags, cull_mask, origin_vec, tmin_f32, dir_vec, tmax_f32,
                ],
            );
            self.b.branch(after_init);
            self.b.label(after_init);
            self.invalidate_cache();

            let lane_more_var = self.b.local_var_init(bool_ty, c_false);
            self.b.store(lane_more_var, can_trace);
            let cand_is_tri_var = self.b.local_var_init(bool_ty, c_false);
            let commit_var = self.b.local_var_init(bool_ty, c_false);

            let loop_hdr = self.b.alloc_id();
            let loop_body = self.b.alloc_id();
            let loop_cont = self.b.alloc_id();
            let loop_merge = self.b.alloc_id();
            self.b.branch(loop_hdr);

            self.b.label(loop_hdr);
            self.invalidate_cache();
            self.b.loop_merge(loop_merge, loop_cont);
            self.b.branch(loop_body);

            self.b.label(loop_body);
            self.b.store(cand_is_tri_var, c_false);
            let cur_more = self.b.load(bool_ty, lane_more_var);
            let step_lbl = self.b.alloc_id();
            let after_step = self.b.alloc_id();
            self.b.selection_merge(after_step);
            self.b.branch_cond(cur_more, step_lbl, after_step);

            self.b.label(step_lbl);
            let still = self
                .b
                .emit_res(OP_RAY_QUERY_PROCEED_KHR, bool_ty, &[rq_var]);
            self.b.store(lane_more_var, still);
            let chk_tri_lbl = self.b.alloc_id();
            let after_chk_tri = self.b.alloc_id();
            self.b.selection_merge(after_chk_tri);
            self.b.branch_cond(still, chk_tri_lbl, after_chk_tri);

            self.b.label(chk_tri_lbl);
            let c_cand = self.b.const_u32(RQ_INTERSECTION_CANDIDATE);
            let ctype = self.b.emit_res(
                OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR,
                u32_ty,
                &[rq_var, c_cand],
            );
            let c_cand_tri = self.b.const_u32(RQ_CANDIDATE_TRIANGLE);
            let is_tri = self.b.emit_res(OP_I_EQUAL, bool_ty, &[ctype, c_cand_tri]);
            self.b.store(cand_is_tri_var, is_tri);
            self.b.branch(after_chk_tri);

            self.b.label(after_chk_tri);
            self.b.branch(after_step);

            self.b.label(after_step);
            self.invalidate_cache();

            let lane_more_now = self.b.load(bool_ty, lane_more_var);
            let (more_lo, more_hi) = self.rq_wave_ballot(lane_more_now)?;
            let more_any_u32 = if self.wave64 {
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[more_lo, more_hi])
            } else {
                more_lo
            };
            let any_more = self
                .b
                .emit_res(OP_I_NOT_EQUAL, bool_ty, &[more_any_u32, c0]);
            let stay_lbl = self.b.alloc_id();
            self.b.selection_merge(stay_lbl);
            self.b.branch_cond(any_more, stay_lbl, loop_merge);

            self.b.label(stay_lbl);
            self.invalidate_cache();

            let cand_tri_now = self.b.load(bool_ty, cand_is_tri_var);
            let (cb_lo, cb_hi) = self.rq_wave_ballot(cand_tri_now)?;
            let cb_any_u32 = if self.wave64 {
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[cb_lo, cb_hi])
            } else {
                cb_lo
            };
            let any_cb = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[cb_any_u32, c0]);
            let run_cb_lbl = self.b.alloc_id();
            let after_cb = self.b.alloc_id();
            self.b.selection_merge(after_cb);
            self.b.branch_cond(any_cb, run_cb_lbl, after_cb);

            self.b.label(run_cb_lbl);
            self.invalidate_cache();
            self.write_sgpr(126, cb_lo);
            if self.wave64 {
                self.write_sgpr(127, cb_hi);
            }

            for &(sr, lane_kind) in &cb.prebound_sgpr_masks {
                let bit = match lane_kind {
                    PreboundLane::Const(true) => self.b.load(bool_ty, cand_is_tri_var),
                    PreboundLane::Const(false) => c_false,
                    PreboundLane::CandFrontFace => {
                        let ff_var = self.b.local_var_init(bool_ty, c_false);
                        self.b.store(ff_var, c_false);
                        let is_c = self.b.load(bool_ty, cand_is_tri_var);
                        let ff_t = self.b.alloc_id();
                        let ff_m = self.b.alloc_id();
                        self.b.selection_merge(ff_m);
                        self.b.branch_cond(is_c, ff_t, ff_m);
                        self.b.label(ff_t);
                        let c_cand = self.b.const_u32(RQ_INTERSECTION_CANDIDATE);
                        let ff = self.b.emit_res(
                            OP_RAY_QUERY_GET_INTERSECTION_FRONT_FACE_KHR,
                            bool_ty,
                            &[rq_var, c_cand],
                        );
                        self.b.store(ff_var, ff);
                        self.b.branch(ff_m);
                        self.b.label(ff_m);
                        self.invalidate_cache();
                        self.b.load(bool_ty, ff_var)
                    }
                };
                let (mlo, mhi) = self.rq_wave_ballot(bit)?;
                self.write_sgpr(sr, mlo);
                if self.wave64 {
                    self.write_sgpr(sr.saturating_add(1), mhi);
                }
            }

            for &(r, var) in &inv_vars {
                if matches!(r, Reg::S(_)) {
                    let v = self.b.load(u32_ty, var);
                    self.rq_write_reg_raw(r, v);
                }
            }
            for &(dst_r, var) in &fwd_vars {
                if matches!(dst_r, Reg::S(_)) {
                    let v = self.b.load(u32_ty, var);
                    self.rq_write_reg_raw(dst_r, v);
                }
            }

            let is_cand_setup = self.b.load(bool_ty, cand_is_tri_var);
            let setup_lbl = self.b.alloc_id();
            let after_setup = self.b.alloc_id();
            self.b.selection_merge(after_setup);
            self.b.branch_cond(is_cand_setup, setup_lbl, after_setup);

            self.b.label(setup_lbl);
            self.invalidate_cache();
            for &(r, var) in &inv_vars {
                if !matches!(r, Reg::S(_)) {
                    let v = self.b.load(u32_ty, var);
                    self.rq_write_reg_raw(r, v);
                }
            }
            for &(dst_r, var) in &fwd_vars {
                if !matches!(dst_r, Reg::S(_)) {
                    let v = self.b.load(u32_ty, var);
                    self.rq_write_reg_raw(dst_r, v);
                }
            }
            for (k, acc) in q.accumulators.iter().enumerate() {
                let v = self.b.load(u32_ty, acc_vars[k]);
                self.rq_write_reg_raw(acc.header_reg, v);
                for &ir in &acc.in_loop_regs {
                    self.rq_write_reg_raw(ir, v);
                }
            }

            let c_cand = self.b.const_u32(RQ_INTERSECTION_CANDIDATE);
            let cand_t_f = self.b.emit_res(
                OP_RAY_QUERY_GET_INTERSECTION_T_KHR,
                f32_ty,
                &[rq_var, c_cand],
            );
            let cand_t_u = self.b.bitcast(u32_ty, cand_t_f);
            self.rq_write_reg_raw(cb.cand_t_reg, cand_t_u);

            if cb.cand_inv_d_reg.is_some() || cb.cand_ff_reg.is_some() {
                let ff = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_FRONT_FACE_KHR,
                    bool_ty,
                    &[rq_var, c_cand],
                );
                if let Some(inv_r) = cb.cand_inv_d_reg {
                    let pos1 = self.b.const_u32(1.0f32.to_bits());
                    let neg1 = self.b.const_u32((-1.0f32).to_bits());
                    let inv_val = self.b.select(u32_ty, ff, pos1, neg1);
                    self.rq_write_reg_raw(inv_r, inv_val);
                }
                if let Some(ff_r) = cb.cand_ff_reg {
                    let c_fe = self.b.const_u32(0xFE);
                    let c_ff_byte = self.b.const_u32(0xFF);
                    let ff_val = self.b.select(u32_ty, ff, c_fe, c_ff_byte);
                    self.rq_write_reg_raw(ff_r, ff_val);
                }
            }
            if cb.cand_u_reg.is_some() || cb.cand_v_reg.is_some() {
                let bary = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_BARYCENTRICS_KHR,
                    vec2_ty,
                    &[rq_var, c_cand],
                );
                if let Some(u_r) = cb.cand_u_reg {
                    let bu = self.b.composite_extract(f32_ty, bary, 0);
                    let bu_u = self.b.bitcast(u32_ty, bu);
                    self.rq_write_reg_raw(u_r, bu_u);
                }
                if let Some(v_r) = cb.cand_v_reg {
                    let bv = self.b.composite_extract(f32_ty, bary, 1);
                    let bv_u = self.b.bitcast(u32_ty, bv);
                    self.rq_write_reg_raw(v_r, bv_u);
                }
            }
            let sentinel = self.b.const_u32(((qidx as u32) + 1) << 3);
            for &r in &cb.cand_tri_regs {
                self.rq_write_reg_raw(r, sentinel);
            }
            for &r in &cb.cand_inst_regs {
                self.rq_write_reg_raw(r, sentinel);
            }
            let flag_init = self.b.const_u32(cb.cand_flag_init);
            for &r in &cb.cand_flag_regs {
                self.rq_write_reg_raw(r, flag_init);
            }

            let c_comm = self.b.const_u32(RQ_INTERSECTION_COMMITTED);
            let comm_ty = self.b.emit_res(
                OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR,
                u32_ty,
                &[rq_var, c_comm],
            );
            let c_comm_tri = self.b.const_u32(RQ_COMMITTED_TRIANGLE);
            let has_comm = self.b.emit_res(OP_I_EQUAL, bool_ty, &[comm_ty, c_comm_tri]);
            let comm_hit_lbl = self.b.alloc_id();
            let comm_miss_lbl = self.b.alloc_id();
            let comm_merge = self.b.alloc_id();
            self.b.selection_merge(comm_merge);
            self.b.branch_cond(has_comm, comm_hit_lbl, comm_miss_lbl);

            self.b.label(comm_hit_lbl);
            self.invalidate_cache();
            let old_t_f = self.b.emit_res(
                OP_RAY_QUERY_GET_INTERSECTION_T_KHR,
                f32_ty,
                &[rq_var, c_comm],
            );
            let old_t_u = self.b.bitcast(u32_ty, old_t_f);
            self.rq_write_reg_raw(cb.committed_t_old_reg, old_t_u);
            if let Some(r) = cb.committed_tri_old_reg {
                self.rq_write_reg_raw(r, sentinel);
            }
            if let Some(r) = cb.committed_inst_old_reg {
                self.rq_write_reg_raw(r, sentinel);
            }
            if cb.committed_u_old_reg.is_some() || cb.committed_v_old_reg.is_some() {
                let obary = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_BARYCENTRICS_KHR,
                    vec2_ty,
                    &[rq_var, c_comm],
                );
                if let Some(r) = cb.committed_u_old_reg {
                    let ou = self.b.composite_extract(f32_ty, obary, 0);
                    let ou_u = self.b.bitcast(u32_ty, ou);
                    self.rq_write_reg_raw(r, ou_u);
                }
                if let Some(r) = cb.committed_v_old_reg {
                    let ov = self.b.composite_extract(f32_ty, obary, 1);
                    let ov_u = self.b.bitcast(u32_ty, ov);
                    self.rq_write_reg_raw(r, ov_u);
                }
            }
            if let Some(r) = cb.committed_ff_old_reg {
                let off = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_FRONT_FACE_KHR,
                    bool_ty,
                    &[rq_var, c_comm],
                );
                let c_fe = self.b.const_u32(0xFE);
                let c_ff_byte = self.b.const_u32(0xFF);
                let off_val = self.b.select(u32_ty, off, c_fe, c_ff_byte);
                self.rq_write_reg_raw(r, off_val);
            }
            self.b.branch(comm_merge);

            self.b.label(comm_miss_lbl);
            self.invalidate_cache();
            let tmax_in_val = self.b.load(u32_ty, tmax_in_var);
            self.rq_write_reg_raw(cb.committed_t_old_reg, tmax_in_val);
            if let Some(r) = cb.committed_tri_old_reg {
                self.rq_write_reg_raw(r, c0);
            }
            if let Some(r) = cb.committed_inst_old_reg {
                self.rq_write_reg_raw(r, c0);
            }
            if let Some(r) = cb.committed_u_old_reg {
                self.rq_write_reg_raw(r, c0);
            }
            if let Some(r) = cb.committed_v_old_reg {
                self.rq_write_reg_raw(r, c0);
            }
            if let Some(r) = cb.committed_ff_old_reg {
                let c_ff_byte = self.b.const_u32(0xFF);
                self.rq_write_reg_raw(r, c_ff_byte);
            }
            self.b.branch(comm_merge);

            self.b.label(comm_merge);
            self.b.branch(after_setup);

            self.b.label(after_setup);
            self.invalidate_cache();

            self.b.store(commit_var, c_false);
            let capture = match cb.commit_decision {
                CommitDecision::Mask {
                    mask_reg,
                    at_offset,
                    invert,
                } => Some((mask_reg, at_offset, invert, commit_var)),
                CommitDecision::Always | CommitDecision::Never => None,
            };
            self.lower_callback_body(&cb.body, capture, cand_is_tri_var)?;

            let is_cand_post = self.b.load(bool_ty, cand_is_tri_var);
            let post_lbl = self.b.alloc_id();
            let after_post = self.b.alloc_id();
            self.b.selection_merge(after_post);
            self.b.branch_cond(is_cand_post, post_lbl, after_post);

            self.b.label(post_lbl);
            self.invalidate_cache();
            let should_commit = match cb.commit_decision {
                CommitDecision::Always => c_true,
                CommitDecision::Never => c_false,
                CommitDecision::Mask { .. } => self.b.load(bool_ty, commit_var),
            };
            let do_commit = self.b.alloc_id();
            let after_commit = self.b.alloc_id();
            self.b.selection_merge(after_commit);
            self.b.branch_cond(should_commit, do_commit, after_commit);

            self.b.label(do_commit);
            self.b.emit(OP_RAY_QUERY_CONFIRM_INTERSECTION_KHR, &[rq_var]);
            if cb.abort_on_commit {
                self.b.emit(OP_RAY_QUERY_TERMINATE_KHR, &[rq_var]);
                self.b.store(lane_more_var, c_false);
            }
            self.b.branch(after_commit);

            self.b.label(after_commit);
            self.invalidate_cache();
            for (k, acc) in q.accumulators.iter().enumerate() {
                let next_v = self.rq_read_reg(acc.next_reg);
                self.b.store(acc_vars[k], next_v);
            }
            self.b.branch(after_post);

            self.b.label(after_post);
            self.invalidate_cache();

            let orig_lo = self.b.load(u32_ty, saved_exec_lo_var);
            self.write_sgpr(126, orig_lo);
            if let Some(hi_var) = saved_exec_hi_var {
                let orig_hi = self.b.load(u32_ty, hi_var);
                self.write_sgpr(127, orig_hi);
            }
            self.b.branch(after_cb);

            self.b.label(after_cb);
            self.b.branch(loop_cont);

            self.b.label(loop_cont);
            self.invalidate_cache();
            self.b.branch(loop_hdr);

            self.b.label(loop_merge);
            self.invalidate_cache();

            for &(r, var) in &inv_vars {
                let v = self.b.load(u32_ty, var);
                self.rq_write_reg_raw(r, v);
            }
        } else {
            let trace_lbl = self.b.alloc_id();
            let after_trace = self.b.alloc_id();
            self.b.selection_merge(after_trace);
            self.b.branch_cond(can_trace, trace_lbl, after_trace);

            self.b.label(trace_lbl);
            let accel = self.rq_top_level_structure(host_tlas_bda, slot_row);
            self.b.emit(
                OP_RAY_QUERY_INITIALIZE_KHR,
                &[
                    rq_var, accel, ray_flags, cull_mask, origin_vec, tmin_f32, dir_vec, tmax_f32,
                ],
            );
            let p_hdr = self.b.alloc_id();
            let p_cont = self.b.alloc_id();
            let p_merge = self.b.alloc_id();
            self.b.branch(p_hdr);
            self.b.label(p_hdr);
            let more = self
                .b
                .emit_res(OP_RAY_QUERY_PROCEED_KHR, bool_ty, &[rq_var]);
            self.b.loop_merge(p_merge, p_cont);
            self.b.branch_cond(more, p_cont, p_merge);
            self.b.label(p_cont);
            self.b.branch(p_hdr);
            self.b.label(p_merge);
            self.b.branch(after_trace);

            self.b.label(after_trace);
            self.invalidate_cache();
        }

        let act_now = self.b.load(bool_ty, lane_active_var);
        let lo_lbl = self.b.alloc_id();
        let after_lo = self.b.alloc_id();
        self.b.selection_merge(after_lo);
        self.b.branch_cond(act_now, lo_lbl, after_lo);

        self.b.label(lo_lbl);
        self.invalidate_cache();

        let valid_tlas_now = self.b.load(bool_ty, valid_tlas_var);
        let has_hit_var = self.b.local_var_init(bool_ty, c_false);
        self.b.store(has_hit_var, c_false);
        let chk_hit = self.b.alloc_id();
        let after_chk_hit = self.b.alloc_id();
        self.b.selection_merge(after_chk_hit);
        self.b.branch_cond(valid_tlas_now, chk_hit, after_chk_hit);
        self.b.label(chk_hit);
        let c_comm = self.b.const_u32(RQ_INTERSECTION_COMMITTED);
        let comm_ty = self.b.emit_res(
            OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR,
            u32_ty,
            &[rq_var, c_comm],
        );
        let c_comm_tri = self.b.const_u32(RQ_COMMITTED_TRIANGLE);
        let hit_b = self.b.emit_res(OP_I_EQUAL, bool_ty, &[comm_ty, c_comm_tri]);
        self.b.store(has_hit_var, hit_b);
        self.b.branch(after_chk_hit);
        self.b.label(after_chk_hit);
        self.invalidate_cache();

        let has_hit = self.b.load(bool_ty, has_hit_var);
        let sentinel = self.b.const_u32(((qidx as u32) + 1) << 3);

        for &(reg, kind) in &q.live_outs {
            match kind {
                LiveOutKind::CommittedHitSentinel => {
                    let v = self.b.select(u32_ty, has_hit, sentinel, c0);
                    self.rq_write_reg_raw(reg, v);
                }
                LiveOutKind::IterOverflowZero => {
                    self.rq_write_reg_raw(reg, c0);
                }
                LiveOutKind::Accumulator(k) => {
                    let v = self.b.load(u32_ty, acc_vars[k]);
                    self.rq_write_reg_raw(reg, v);
                }
                _ => {}
            }
        }
        for (k, acc) in q.accumulators.iter().enumerate() {
            let v = self.b.load(u32_ty, acc_vars[k]);
            for &r in &acc.out_regs {
                self.rq_write_reg_raw(r, v);
            }
        }

        let needs_hit_getters = q.live_outs.iter().any(|&(_, k)| {
            matches!(
                k,
                LiveOutKind::CommittedRayT
                    | LiveOutKind::CommittedBaryU
                    | LiveOutKind::CommittedBaryV
                    | LiveOutKind::CommittedFrontFace
            )
        });
        if needs_hit_getters {
            let hit_lbl = self.b.alloc_id();
            let miss_lbl = self.b.alloc_id();
            let hm_merge = self.b.alloc_id();
            self.b.selection_merge(hm_merge);
            self.b.branch_cond(has_hit, hit_lbl, miss_lbl);

            self.b.label(hit_lbl);
            self.invalidate_cache();
            let c_comm = self.b.const_u32(RQ_INTERSECTION_COMMITTED);
            let mut bary_cache = None;
            let mut ff_cache = None;
            let mut t_cache = None;
            for &(reg, kind) in &q.live_outs {
                match kind {
                    LiveOutKind::CommittedRayT => {
                        let t_u = *t_cache.get_or_insert_with(|| {
                            let tf = self.b.emit_res(
                                OP_RAY_QUERY_GET_INTERSECTION_T_KHR,
                                f32_ty,
                                &[rq_var, c_comm],
                            );
                            self.b.bitcast(u32_ty, tf)
                        });
                        self.rq_write_reg_raw(reg, t_u);
                    }
                    LiveOutKind::CommittedBaryU => {
                        let bary = *bary_cache.get_or_insert_with(|| {
                            self.b.emit_res(
                                OP_RAY_QUERY_GET_INTERSECTION_BARYCENTRICS_KHR,
                                vec2_ty,
                                &[rq_var, c_comm],
                            )
                        });
                        let bu = self.b.composite_extract(f32_ty, bary, 0);
                        let bu_u = self.b.bitcast(u32_ty, bu);
                        self.rq_write_reg_raw(reg, bu_u);
                    }
                    LiveOutKind::CommittedBaryV => {
                        let bary = *bary_cache.get_or_insert_with(|| {
                            self.b.emit_res(
                                OP_RAY_QUERY_GET_INTERSECTION_BARYCENTRICS_KHR,
                                vec2_ty,
                                &[rq_var, c_comm],
                            )
                        });
                        let bv = self.b.composite_extract(f32_ty, bary, 1);
                        let bv_u = self.b.bitcast(u32_ty, bv);
                        self.rq_write_reg_raw(reg, bv_u);
                    }
                    LiveOutKind::CommittedFrontFace => {
                        let ff_u = *ff_cache.get_or_insert_with(|| {
                            let ff = self.b.emit_res(
                                OP_RAY_QUERY_GET_INTERSECTION_FRONT_FACE_KHR,
                                bool_ty,
                                &[rq_var, c_comm],
                            );
                            let c_fe = self.b.const_u32(0xFE);
                            let c_ff_byte = self.b.const_u32(0xFF);
                            self.b.select(u32_ty, ff, c_fe, c_ff_byte)
                        });
                        self.rq_write_reg_raw(reg, ff_u);
                    }
                    _ => {}
                }
            }
            self.b.branch(hm_merge);

            self.b.label(miss_lbl);
            self.invalidate_cache();
            let tmax_in_val = self.b.load(u32_ty, tmax_in_var);
            for &(reg, kind) in &q.live_outs {
                if kind == LiveOutKind::CommittedRayT {
                    self.rq_write_reg_raw(reg, tmax_in_val);
                }
            }
            self.b.branch(hm_merge);

            self.b.label(hm_merge);
            self.invalidate_cache();
        }

        self.b.branch(after_lo);
        self.b.label(after_lo);
        self.invalidate_cache();
        let _ = c1;
        Ok(())
    }

    fn lower_callback_body(
        &mut self,
        body: &CallbackBody,
        commit_capture: Option<(u8, usize, bool, u32)>,
        cand_is_tri_var: u32,
    ) -> Result<(), SpirvError> {
        let prev_orig_blk = self.rq_cb_orig_block.take();
        let prev_capture = std::mem::replace(&mut self.rq_cb_commit_capture, commit_capture);
        let prev_cand_tri = self.rq_cb_cand_tri_var.replace(cand_is_tri_var);
        let prev_exec_all = self.exec_all;
        self.exec_all = false;

        let res = match body {
            CallbackBody::Inline { orig_block, insts } => {
                self.rq_cb_orig_block = Some(*orig_block);
                let mut r = Ok(());
                for inst in insts {
                    r = self.lower_inst(inst);
                    if r.is_err() {
                        break;
                    }
                }
                r
            }
            CallbackBody::Blocks { sub_cfg } => self.lower_callback_sub_cfg(sub_cfg),
        };

        self.rq_cb_orig_block = prev_orig_blk;
        self.rq_cb_commit_capture = prev_capture;
        self.rq_cb_cand_tri_var = prev_cand_tri;
        self.exec_all = prev_exec_all;
        res
    }

    fn lower_callback_block(&mut self, sub: &CallbackSubCfg, sub_b: usize) -> Result<(), SpirvError> {
        self.rq_cb_orig_block = Some(sub.orig_block_ids[sub_b]);
        self.exec_all = false;
        for inst in &sub.cfg.blocks[sub_b].insts {
            self.lower_inst(inst)?;
        }
        Ok(())
    }

    fn lower_callback_sub_cfg(&mut self, sub: &CallbackSubCfg) -> Result<(), SpirvError> {
        if sub.cfg.blocks.is_empty() {
            return Ok(());
        }
        if sub.cfg.blocks.len() == 1 && matches!(sub.cfg.blocks[0].term, Terminator::End) {
            self.lower_callback_block(sub, 0)?;
            return Ok(());
        }

        let plan = sub.cfg.plan();
        if let CfgPlan::Structured(region) = plan
            && !cb_region_has_end_in_loop(&region, false)
        {
            let wrap_hdr = self.b.alloc_id();
            let wrap_body = self.b.alloc_id();
            let wrap_cont = self.b.alloc_id();
            let cb_done = self.b.alloc_id();
            self.b.branch(wrap_hdr);
            self.b.label(wrap_hdr);
            self.invalidate_cache();
            self.b.loop_merge(cb_done, wrap_cont);
            self.b.branch(wrap_body);
            self.b.label(wrap_body);
            self.invalidate_cache();

            let ended = self.lower_cb_region(&region, sub, cb_done)?;
            if !ended {
                self.b.branch(cb_done);
            }
            self.b.label(wrap_cont);
            self.b.branch(wrap_hdr);
            self.b.label(cb_done);
            self.invalidate_cache();
            return Ok(());
        }

        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let c0 = self.b.const_u32(0);
        let n_blocks = sub.cfg.blocks.len() as u32;
        let n_blocks_c = self.b.const_u32(n_blocks);
        let end_pc = self.b.const_u32(u32::MAX);
        let cb_pc_var = self.b.local_var_init(u32_ty, c0);
        self.b.store(cb_pc_var, c0);

        let loop_hdr = self.b.alloc_id();
        let loop_body = self.b.alloc_id();
        let loop_cont = self.b.alloc_id();
        let loop_merge = self.b.alloc_id();
        self.b.branch(loop_hdr);

        self.b.label(loop_hdr);
        self.invalidate_cache();
        let cur_pc = self.b.load(u32_ty, cb_pc_var);
        let keep = self
            .b
            .emit_res(OP_U_LESS_THAN, bool_ty, &[cur_pc, n_blocks_c]);
        self.b.loop_merge(loop_merge, loop_cont);
        self.b.branch_cond(keep, loop_body, loop_merge);

        self.b.label(loop_body);
        let sw_merge = self.b.alloc_id();
        let def_lbl = self.b.alloc_id();
        let case_lbls: Vec<u32> = (0..sub.cfg.blocks.len())
            .map(|_| self.b.alloc_id())
            .collect();
        let cases: Vec<(u32, u32)> = (0..sub.cfg.blocks.len())
            .map(|i| (i as u32, case_lbls[i]))
            .collect();
        self.b.selection_merge(sw_merge);
        self.b.switch(cur_pc, def_lbl, &cases);

        for (i, blk) in sub.cfg.blocks.iter().enumerate() {
            self.b.label(case_lbls[i]);
            self.invalidate_cache();
            self.lower_callback_block(sub, i)?;
            match blk.term {
                Terminator::Jump(t) => {
                    let tc = self.b.const_u32(t as u32);
                    self.b.store(cb_pc_var, tc);
                }
                Terminator::Branch {
                    cond_op,
                    taken,
                    not_taken,
                } => {
                    let cond = self.eval_branch_cond(cond_op);
                    let tc = self.b.const_u32(taken as u32);
                    let fc = self.b.const_u32(not_taken as u32);
                    let next = self.b.select(u32_ty, cond, tc, fc);
                    self.b.store(cb_pc_var, next);
                }
                _ => {
                    self.b.store(cb_pc_var, end_pc);
                }
            }
            self.b.branch(sw_merge);
        }

        self.b.label(def_lbl);
        self.b.store(cb_pc_var, end_pc);
        self.b.branch(sw_merge);

        self.b.label(sw_merge);
        self.b.branch(loop_cont);

        self.b.label(loop_cont);
        self.b.branch(loop_hdr);

        self.b.label(loop_merge);
        self.invalidate_cache();
        Ok(())
    }

    fn lower_cb_region(
        &mut self,
        region: &Region,
        sub: &CallbackSubCfg,
        cb_done: u32,
    ) -> Result<bool, SpirvError> {
        match region {
            Region::Block(b) => {
                self.lower_callback_block(sub, *b)?;
                Ok(false)
            }
            Region::End(b) => {
                self.lower_callback_block(sub, *b)?;
                self.b.branch(cb_done);
                Ok(true)
            }
            Region::Seq(items) => {
                for item in items {
                    if self.lower_cb_region(item, sub, cb_done)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Region::If {
                header,
                cond_op,
                then_body,
                else_body,
            } => {
                self.lower_callback_block(sub, *header)?;
                let cond = self.eval_branch_cond(cond_op);
                let merge_lbl = self.b.alloc_id();
                let then_lbl = self.b.alloc_id();
                if let Some(else_r) = else_body {
                    let else_lbl = self.b.alloc_id();
                    self.b.selection_merge(merge_lbl);
                    self.b.branch_cond(cond, then_lbl, else_lbl);

                    self.b.label(then_lbl);
                    self.invalidate_cache();
                    let t_ended = self.lower_cb_region(then_body, sub, cb_done)?;
                    if !t_ended {
                        self.b.branch(merge_lbl);
                    }

                    self.b.label(else_lbl);
                    self.invalidate_cache();
                    let e_ended = self.lower_cb_region(else_r, sub, cb_done)?;
                    if !e_ended {
                        self.b.branch(merge_lbl);
                    }

                    self.b.label(merge_lbl);
                    self.invalidate_cache();
                    if t_ended && e_ended {
                        self.b.unreachable();
                        return Ok(true);
                    }
                } else {
                    self.b.selection_merge(merge_lbl);
                    self.b.branch_cond(cond, then_lbl, merge_lbl);
                    self.b.label(then_lbl);
                    self.invalidate_cache();
                    let t_ended = self.lower_cb_region(then_body, sub, cb_done)?;
                    if !t_ended {
                        self.b.branch(merge_lbl);
                    }
                    self.b.label(merge_lbl);
                    self.invalidate_cache();
                }
                Ok(false)
            }
            Region::Loop(body) => {
                let hdr = self.b.alloc_id();
                let entry = self.b.alloc_id();
                let cont = self.b.alloc_id();
                let merge = self.b.alloc_id();
                self.b.branch(hdr);
                self.b.label(hdr);
                self.invalidate_cache();
                self.b.loop_merge(merge, cont);
                self.b.branch(entry);
                self.b.label(entry);
                self.invalidate_cache();
                self.loops.push((merge, cont, false));
                let ended = self.lower_cb_region(body, sub, cb_done)?;
                if !ended {
                    self.b.branch(cont);
                }
                let (_, _, broke) = self.loops.pop().unwrap_or((merge, cont, true));
                self.b.label(cont);
                self.invalidate_cache();
                self.b.branch(hdr);
                self.b.label(merge);
                self.invalidate_cache();
                if broke {
                    Ok(false)
                } else {
                    self.b.unreachable();
                    Ok(true)
                }
            }
            Region::Break => {
                let top = self
                    .loops
                    .last_mut()
                    .ok_or_else(|| SpirvError::Lowering("callback break outside loop".into()))?;
                top.2 = true;
                let merge = top.0;
                self.b.branch(merge);
                Ok(true)
            }
            Region::Continue => {
                let cont = self
                    .loops
                    .last()
                    .ok_or_else(|| SpirvError::Lowering("callback continue outside loop".into()))?
                    .1;
                self.b.branch(cont);
                Ok(true)
            }
            Region::Return => {
                self.b.branch(cb_done);
                Ok(true)
            }
            Region::Exit(i) => {
                let var = self.exit_var();
                let v = self.b.const_u32(*i);
                self.b.store(var, v);
                let top = self
                    .loops
                    .last_mut()
                    .ok_or_else(|| SpirvError::Lowering("callback exit outside loop".into()))?;
                top.2 = true;
                let merge = top.0;
                self.b.branch(merge);
                Ok(true)
            }
            Region::Dispatch(arms) => {
                let var = self.exit_var();
                let u32_ty = self.b.ty_u32();
                let sel = self.b.load(u32_ty, var);
                let merge_lbl = self.b.alloc_id();
                let labels: Vec<u32> = (0..arms.len()).map(|_| self.b.alloc_id()).collect();
                let def_lbl = labels[0];
                let cases: Vec<(u32, u32)> = (1..arms.len())
                    .map(|i| (i as u32, labels[i]))
                    .collect();
                self.b.selection_merge(merge_lbl);
                self.b.switch(sel, def_lbl, &cases);
                let mut all_ended = true;
                for (i, arm) in arms.iter().enumerate() {
                    self.b.label(labels[i]);
                    self.invalidate_cache();
                    let ended = self.lower_cb_region(arm, sub, cb_done)?;
                    if !ended {
                        all_ended = false;
                        self.b.branch(merge_lbl);
                    }
                }
                self.b.label(merge_lbl);
                self.invalidate_cache();
                if all_ended {
                    self.b.unreachable();
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }

    pub(crate) fn rq_capture_callback_commit(&mut self, inst_offset: usize) {
        let Some((mask_reg, at_offset, invert, commit_var)) = self.rq_cb_commit_capture else {
            return;
        };
        if inst_offset != at_offset {
            return;
        }
        let bool_ty = self.b.ty_bool();
        let c0 = self.b.const_u32(0);
        let m_lo = self.read_sgpr(mask_reg);
        let m_hi = if self.wave64 {
            self.read_sgpr(mask_reg.saturating_add(1))
        } else {
            c0
        };
        let mut bit = self.lane_bit_from_mask(m_lo, m_hi);
        if invert {
            bit = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[bit]);
        }
        let act = self.exec_active();
        let prev = self.b.load(bool_ty, commit_var);
        let next = self.b.select(bool_ty, act, bit, prev);
        self.b.store(commit_var, next);
    }

    pub(crate) fn emit_rq_merge_snapshot(&mut self, block_id: usize) {
        let Some(midxs) = self.rq.merged_by_block.get(&block_id).cloned() else {
            return;
        };
        for midx in midxs {
            let inst_reg = self.rq.merged_queries[midx].inst_reg;
            let val = self.read_vgpr(inst_reg);
            let sel_var = self.rq_merge_sel_var(midx);
            self.b.store(sel_var, val);
        }
    }

    pub(crate) fn emit_rq_attr_load(
        &mut self,
        fields: &Fields,
        al: AttrLoad,
    ) -> Result<(), SpirvError> {
        let Fields::Flat {
            dst: Some(Operand::Vector {
                reg: dst_reg,
                dwords,
            }),
            ..
        } = *fields
        else {
            return Err(SpirvError::Lowering(
                "lifted ray-query attr load has no vector dst".into(),
            ));
        };

        if let AttrKind::ConstU32(k) = al.kind {
            let kv = self.b.const_u32(k);
            self.write_vgpr(dst_reg, kv);
            return Ok(());
        }

        let u32_ty = self.b.ty_u32();
        let c0 = self.b.const_u32(0);
        let n_words = usize::from(dwords).clamp(1, 4);
        let mut out_vars = Vec::with_capacity(n_words);
        for _ in 0..n_words {
            let v = self.b.local_var_init(u32_ty, c0);
            self.b.store(v, c0);
            out_vars.push(v);
        }

        match al.source {
            AttrSource::Single(qidx) => {
                self.emit_rq_attr_from_handle(qidx, al.candidate, al.kind, &out_vars);
            }
            AttrSource::Merged(midx) => {
                let queries = self.rq.merged_queries[midx].queries.clone();
                let sel_var = self.rq_merge_sel_var(midx);
                let sel = self.b.load(u32_ty, sel_var);
                let sw_merge = self.b.alloc_id();
                let def_lbl = self.b.alloc_id();
                let case_lbls: Vec<u32> = (0..queries.len()).map(|_| self.b.alloc_id()).collect();
                let cases: Vec<(u32, u32)> = queries
                    .iter()
                    .enumerate()
                    .map(|(i, &qidx)| ((((qidx as u32) + 1) << 3), case_lbls[i]))
                    .collect();
                self.b.selection_merge(sw_merge);
                self.b.switch(sel, def_lbl, &cases);
                for (i, &qidx) in queries.iter().enumerate() {
                    self.b.label(case_lbls[i]);
                    self.invalidate_cache();
                    self.emit_rq_attr_from_handle(qidx, al.candidate, al.kind, &out_vars);
                    self.b.branch(sw_merge);
                }
                self.b.label(def_lbl);
                self.b.branch(sw_merge);
                self.b.label(sw_merge);
                self.invalidate_cache();
            }
        }

        for (k, &var) in out_vars.iter().enumerate() {
            let val = self.b.load(u32_ty, var);
            self.write_vgpr(dst_reg.saturating_add(k as u8), val);
        }
        Ok(())
    }

    fn emit_rq_attr_from_handle(
        &mut self,
        qidx: usize,
        candidate: bool,
        kind: AttrKind,
        out_vars: &[u32],
    ) {
        let rq_var = self.rq_var(qidx);
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let inter = self.b.const_u32(if candidate {
            RQ_INTERSECTION_CANDIDATE
        } else {
            RQ_INTERSECTION_COMMITTED
        });

        if candidate {
            let Some(cand_var) = self.rq_cb_cand_tri_var else {
                return;
            };
            let is_cand = self.b.load(bool_ty, cand_var);
            let hit_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(is_cand, hit_lbl, merge_lbl);

            self.b.label(hit_lbl);
            self.invalidate_cache();
            self.emit_rq_attr_getter(rq_var, inter, kind, out_vars);
            self.b.branch(merge_lbl);
            self.b.label(merge_lbl);
            self.invalidate_cache();
            return;
        }

        let rq_inited_var = self.rq_inited_var(qidx);
        let expected_tri = self.b.const_u32(RQ_COMMITTED_TRIANGLE);
        let inited = self.b.load(bool_ty, rq_inited_var);
        let check_lbl = self.b.alloc_id();
        let outer_merge = self.b.alloc_id();
        self.b.selection_merge(outer_merge);
        self.b.branch_cond(inited, check_lbl, outer_merge);

        self.b.label(check_lbl);
        self.invalidate_cache();
        let cur_ty = self.b.emit_res(
            OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR,
            u32_ty,
            &[rq_var, inter],
        );
        let is_tri = self.b.emit_res(OP_I_EQUAL, bool_ty, &[cur_ty, expected_tri]);
        let hit_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(is_tri, hit_lbl, merge_lbl);

        self.b.label(hit_lbl);
        self.invalidate_cache();
        self.emit_rq_attr_getter(rq_var, inter, kind, out_vars);
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        self.b.branch(outer_merge);
        self.b.label(outer_merge);
        self.invalidate_cache();
    }

    fn emit_rq_attr_getter(
        &mut self,
        rq_var: u32,
        inter: u32,
        kind: AttrKind,
        out_vars: &[u32],
    ) {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        match kind {
            AttrKind::InstanceId => {
                let v = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_CUSTOM_INDEX_KHR,
                    u32_ty,
                    &[rq_var, inter],
                );
                self.b.store(out_vars[0], v);
            }
            AttrKind::InstanceIndex => {
                let v = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_ID_KHR,
                    u32_ty,
                    &[rq_var, inter],
                );
                self.b.store(out_vars[0], v);
            }
            AttrKind::InstanceContribution => {
                let v = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_SBT_OFFSET_KHR,
                    u32_ty,
                    &[rq_var, inter],
                );
                self.b.store(out_vars[0], v);
            }
            AttrKind::GeometryIndexShl8 => {
                let g = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_GEOMETRY_INDEX_KHR,
                    u32_ty,
                    &[rq_var, inter],
                );
                let c8 = self.b.const_u32(8);
                let shl = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[g, c8]);
                self.b.store(out_vars[0], shl);
            }
            AttrKind::PrimitiveIndex => {
                let v = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_PRIMITIVE_INDEX_KHR,
                    u32_ty,
                    &[rq_var, inter],
                );
                self.b.store(out_vars[0], v);
            }
            AttrKind::ObjToWorldRow(row) => {
                let mat_ty = self.b.ty_mat4x3_f32();
                let o2w = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_OBJECT_TO_WORLD_KHR,
                    mat_ty,
                    &[rq_var, inter],
                );
                let r = u32::from(row.min(2));
                for (col, &var) in out_vars.iter().enumerate().take(4) {
                    let f = self.b.composite_extract_chain(f32_ty, o2w, &[col as u32, r]);
                    let u = self.b.bitcast(u32_ty, f);
                    self.b.store(var, u);
                }
            }
            AttrKind::TriVertex(vidx) => {
                self.rq_enable_position_fetch();
                let vec3_ty = self.b.ty_vec(f32_ty, 3);
                let arr3_ty = self.b.ty_array(vec3_ty, 3);
                let verts = self.b.emit_res(
                    OP_RAY_QUERY_GET_INTERSECTION_TRIANGLE_VERTEX_POSITIONS_KHR,
                    arr3_ty,
                    &[rq_var, inter],
                );
                let v = u32::from(vidx.min(2));
                for (comp, &var) in out_vars.iter().enumerate().take(3) {
                    let f = self.b.composite_extract_chain(f32_ty, verts, &[v, comp as u32]);
                    let u = self.b.bitcast(u32_ty, f);
                    self.b.store(var, u);
                }
            }
            AttrKind::ConstU32(k) => {
                let kv = self.b.const_u32(k);
                self.b.store(out_vars[0], kv);
            }
        }
    }
}

fn cb_region_has_end_in_loop(region: &Region, in_loop: bool) -> bool {
    match region {
        Region::End(_) | Region::Return => in_loop,
        Region::Block(_) | Region::Break | Region::Continue | Region::Exit(_) => false,
        Region::Seq(items) | Region::Dispatch(items) => {
            items.iter().any(|r| cb_region_has_end_in_loop(r, in_loop))
        }
        Region::If {
            then_body,
            else_body,
            ..
        } => {
            cb_region_has_end_in_loop(then_body, in_loop)
                || else_body
                    .as_ref()
                    .is_some_and(|e| cb_region_has_end_in_loop(e, in_loop))
        }
        Region::Loop(body) => cb_region_has_end_in_loop(body, true),
    }
}
