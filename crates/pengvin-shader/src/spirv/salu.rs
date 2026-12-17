use crate::gfx10::{Instruction, NULL, Operand};

use super::SpirvError;
use super::buffer_modes::KnownModes;
use super::lower::{CachedSBufferVSharp, LoweringCtx, SaluBoolKind, classify_salu_bool};
use super::ops::*;

impl<'a> LoweringCtx<'a> {
    pub(crate) fn lower_salu(
        &mut self,
        inst: &Instruction,
        name: &str,
        dst: Option<Operand>,
        src: &[Operand],
        imm: Option<u16>,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero32 = self.b.const_u32(0);
        let zero64 = self.b.const_u64(0);

        let dst_code = match dst {
            Some(Operand::Scalar { code, .. }) => code,
            _ => NULL,
        };

        // Propagate or elide SALU bitwise lane-mask ops when all operands resolve to per-lane
        // booleans (`lane_bool_cache`, `EXEC`, or all-0 / all-1 constants).
        let propagated_bool = if self.lane_bool_elision_enabled()
            && self.lane_bool_pass_active
            && (self.cur_elide_salu_bool || self.cur_cache_salu_bool)
            && dst_code < 108
            && (!self.wave64 || dst_code < 107)
            && !self.in_region
            && let Some(kind) = classify_salu_bool(name, self.wave64)
        {
            let can_use_exec_bit = self.can_use_exec_lane_bool();
            let resolve = |ctx: &mut Self, op: &Operand| -> Option<(u32, bool)> {
                match *op {
                    Operand::Scalar { code, .. } if code == 126 && can_use_exec_bit => {
                        Some((ctx.exec_active(), true))
                    }
                    Operand::Scalar { code, .. } if code < 108 && (!ctx.wave64 || code < 107) => {
                        ctx.lane_bool_cache.get(&code).copied().map(|b| (b, true))
                    }
                    Operand::Const(128) | Operand::Literal(0) => {
                        Some((ctx.b.const_bool(false), false))
                    }
                    Operand::Const(193) => Some((ctx.b.const_bool(true), false)),
                    Operand::Literal(u32::MAX) if !ctx.wave64 => {
                        Some((ctx.b.const_bool(true), false))
                    }
                    _ => None,
                }
            };
            let s0 = src.first().and_then(|o| resolve(self, o));
            let s1 = if kind.is_unary() {
                Some((0, false))
            } else {
                src.get(1).and_then(|o| resolve(self, o))
            };
            if let (Some((b0, u0)), Some((b1, u1))) = (s0, s1)
                && (u0 || u1)
            {
                let res_b = match kind {
                    SaluBoolKind::Mov => b0,
                    SaluBoolKind::Not => self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[b0]),
                    SaluBoolKind::And => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[b0, b1]),
                    SaluBoolKind::Or => self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b0, b1]),
                    SaluBoolKind::Xor => self.b.emit_res(OP_LOGICAL_NOT_EQUAL, bool_ty, &[b0, b1]),
                    SaluBoolKind::AndN2 => {
                        let nb1 = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[b1]);
                        self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[b0, nb1])
                    }
                    SaluBoolKind::OrN2 => {
                        let nb1 = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[b1]);
                        self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b0, nb1])
                    }
                    SaluBoolKind::Nand => {
                        let a = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[b0, b1]);
                        self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[a])
                    }
                    SaluBoolKind::Nor => {
                        let o = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b0, b1]);
                        self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[o])
                    }
                    SaluBoolKind::Xnor => self.b.emit_res(OP_LOGICAL_EQUAL, bool_ty, &[b0, b1]),
                };
                if self.cur_elide_salu_bool {
                    if self.wave64 && dst_code > 0 {
                        self.lane_bool_cache.remove(&(dst_code - 1));
                    }
                    if self.wave64 {
                        self.lane_bool_cache.remove(&(dst_code + 1));
                    }
                    self.lane_bool_cache.insert(dst_code, res_b);
                    return Ok(());
                }
                Some(res_b)
            } else {
                return Err(SpirvError::Lowering(format!(
                    "planned lane-bool SALU op `{name}` at +{:#x} missed cached operand(s)",
                    inst.offset
                )));
            }
        } else {
            None
        };

        let write32_nz = |ctx: &mut Self, res: u32| {
            // Exec-dst (finding 2): lane L takes bit L of the value, not value!=0.
            if dst_code == 126 || (dst_code == 127 && ctx.wave64) {
                // Run45 forced-accept: keep restored full exec across 091c.
                if ctx.at == 0x91c
                    && std::env::var_os("PENGVIN_FORCE_ACCEPT").is_some_and(|v| !v.is_empty() && v != "0")
                {
                    return;
                }
                // S8: exec-dst stores the computed value direct. Ballot
                // reconstruction dropped result bits outside the active set
                // (exec-dst write loss at 0904); the direct store is the
                // upstream-equivalent semantics (formerly the env-gated
                // PENGVIN_EXEC_BYPASS_BALLOT Sketch A path, now unconditional).
                ctx.write_sgpr(dst_code, res);
                let nz = ctx.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[res, zero32]);
                ctx.write_scc(nz);
                return;
            }
            ctx.write_sgpr(dst_code, res);
            let nz = ctx.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[res, zero32]);
            ctx.write_scc(nz);
        };
        let write64_nz = |ctx: &mut Self, res: u32| {
            ctx.write_sgpr64(dst_code, res);
            let nz = ctx.scc_from_u64_nz(res);
            ctx.write_scc(nz);
        };

        match name {
            "s_mov_b32" => {
                let v = self.read_op_u32(&src[0]);
                self.write_sgpr(dst_code, v);
            }
            "s_mov_b64" => {
                let v = self.read_op_u64(&src[0]);
                self.write_sgpr64(dst_code, v);
            }
            "s_movk_i32" => {
                let v = self.b.const_u32(i32::from(imm.unwrap_or(0) as i16) as u32);
                self.write_sgpr(dst_code, v);
            }
            "s_cmov_b32" => {
                let scc = self.read_scc();
                let v = self.read_op_u32(&src[0]);
                let old = self.read_sgpr(dst_code);
                let res = self.b.select(u32_ty, scc, v, old);
                self.write_sgpr(dst_code, res);
            }
            "s_cmov_b64" => {
                let scc = self.read_scc();
                let v = self.read_op_u64(&src[0]);
                let old = self.read_sgpr64(dst_code);
                let res = self.b.select(u64_ty, scc, v, old);
                self.write_sgpr64(dst_code, res);
            }
            "s_cmovk_i32" => {
                let scc = self.read_scc();
                let v = self.b.const_u32(i32::from(imm.unwrap_or(0) as i16) as u32);
                let old = self.read_sgpr(dst_code);
                let res = self.b.select(u32_ty, scc, v, old);
                self.write_sgpr(dst_code, res);
            }
            "s_cselect_b32" => {
                let scc = self.read_scc();
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let res = self.b.select(u32_ty, scc, a, b);
                self.write_sgpr(dst_code, res);
            }
            "s_cselect_b64" => {
                let scc = self.read_scc();
                let a = self.read_op_u64(&src[0]);
                let b = self.read_op_u64(&src[1]);
                let res = self.b.select(u64_ty, scc, a, b);
                self.write_sgpr64(dst_code, res);
            }

            "s_add_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let carry_ty = self.b.ty_carry_result();
                let pair = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[a, b]);
                let sum = self.b.composite_extract(u32_ty, pair, 0);
                let carry = self.b.composite_extract(u32_ty, pair, 1);
                let c = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[carry, zero32]);
                self.write_sgpr(dst_code, sum);
                self.write_scc(c);
            }
            "s_add_i32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let sum = self.b.emit_res(OP_I_ADD, u32_ty, &[a, b]);
                let x1 = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, sum]);
                let x2 = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[b, sum]);
                let ov = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x1, x2]);
                let sgn = self.b.const_u32(0x8000_0000);
                let ov_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ov, sgn]);
                let scc = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[ov_bit, zero32]);
                self.write_sgpr(dst_code, sum);
                self.write_scc(scc);
            }
            "s_sub_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let carry_ty = self.b.ty_carry_result();
                let pair = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[a, b]);
                let diff = self.b.composite_extract(u32_ty, pair, 0);
                let borrow = self.b.composite_extract(u32_ty, pair, 1);
                let c = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[borrow, zero32]);
                self.write_sgpr(dst_code, diff);
                self.write_scc(c);
            }
            "s_sub_i32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let diff = self.b.emit_res(OP_I_SUB, u32_ty, &[a, b]);
                let x1 = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
                let x2 = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, diff]);
                let ov = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x1, x2]);
                let sgn = self.b.const_u32(0x8000_0000);
                let ov_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ov, sgn]);
                let scc = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[ov_bit, zero32]);
                self.write_sgpr(dst_code, diff);
                self.write_scc(scc);
            }
            "s_addc_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let scc = self.read_scc();
                let one = self.b.const_u32(1);
                let cin = self.b.select(u32_ty, scc, one, zero32);
                let carry_ty = self.b.ty_carry_result();
                let p1 = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[a, b]);
                let s1 = self.b.composite_extract(u32_ty, p1, 0);
                let c1 = self.b.composite_extract(u32_ty, p1, 1);
                let p2 = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[s1, cin]);
                let sum = self.b.composite_extract(u32_ty, p2, 0);
                let c2 = self.b.composite_extract(u32_ty, p2, 1);
                let cout = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[c1, c2]);
                let scc_out = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[cout, zero32]);
                self.write_sgpr(dst_code, sum);
                self.write_scc(scc_out);
            }
            "s_subb_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let scc = self.read_scc();
                let one = self.b.const_u32(1);
                let bin = self.b.select(u32_ty, scc, one, zero32);
                let carry_ty = self.b.ty_carry_result();
                let p1 = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[a, b]);
                let d1 = self.b.composite_extract(u32_ty, p1, 0);
                let b1 = self.b.composite_extract(u32_ty, p1, 1);
                let p2 = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[d1, bin]);
                let diff = self.b.composite_extract(u32_ty, p2, 0);
                let b2 = self.b.composite_extract(u32_ty, p2, 1);
                let bout = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[b1, b2]);
                let scc_out = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bout, zero32]);
                self.write_sgpr(dst_code, diff);
                self.write_scc(scc_out);
            }
            "s_addk_i32" => {
                let a = self.read_sgpr(dst_code);
                let b = match self.selected_addend {
                    Some((site, value)) if site == inst.offset => value,
                    _ => self.b.const_u32(i32::from(imm.unwrap_or(0) as i16) as u32),
                };
                let sum = self.b.emit_res(OP_I_ADD, u32_ty, &[a, b]);
                let x1 = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, sum]);
                let x2 = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[b, sum]);
                let ov = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x1, x2]);
                let sgn = self.b.const_u32(0x8000_0000);
                let ov_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ov, sgn]);
                let scc = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[ov_bit, zero32]);
                self.write_sgpr(dst_code, sum);
                self.write_scc(scc);
            }
            "s_mul_i32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let res = self.b.emit_res(OP_I_MUL, u32_ty, &[a, b]);
                self.write_sgpr(dst_code, res);
            }
            "s_mulk_i32" => {
                let a = self.read_sgpr(dst_code);
                let b = self.b.const_u32(i32::from(imm.unwrap_or(0) as i16) as u32);
                let res = self.b.emit_res(OP_I_MUL, u32_ty, &[a, b]);
                self.write_sgpr(dst_code, res);
            }
            "s_mul_hi_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let carry_ty = self.b.ty_carry_result();
                let pair = self.b.emit_res(OP_U_MUL_EXTENDED, carry_ty, &[a, b]);
                let hi = self.b.composite_extract(u32_ty, pair, 1);
                self.write_sgpr(dst_code, hi);
            }
            "s_mul_hi_i32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let carry_ty = self.b.ty_carry_result();
                let pair = self.b.emit_res(OP_S_MUL_EXTENDED, carry_ty, &[a, b]);
                let hi = self.b.composite_extract(u32_ty, pair, 1);
                self.write_sgpr(dst_code, hi);
            }
            "s_min_i32" | "s_min_u32" | "s_max_i32" | "s_max_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let cmp_op = match name {
                    "s_min_i32" => OP_S_LESS_THAN,
                    "s_min_u32" => OP_U_LESS_THAN,
                    "s_max_i32" => OP_S_GREATER_THAN,
                    _ => OP_U_GREATER_THAN,
                };
                let cond = self.b.emit_res(cmp_op, bool_ty, &[a, b]);
                let res = self.b.select(u32_ty, cond, a, b);
                self.write_sgpr(dst_code, res);
                self.write_scc(cond);
            }
            "s_abs_i32" => {
                let a = self.read_op_u32(&src[0]);
                let res = self.b.glsl(u32_ty, GLSL_S_ABS, &[a]);
                write32_nz(self, res);
            }
            "s_absdiff_i32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let diff = self.b.emit_res(OP_I_SUB, u32_ty, &[a, b]);
                let res = self.b.glsl(u32_ty, GLSL_S_ABS, &[diff]);
                write32_nz(self, res);
            }

            "s_lshl1_add_u32" | "s_lshl2_add_u32" | "s_lshl3_add_u32" | "s_lshl4_add_u32" => {
                let sh = match name {
                    "s_lshl1_add_u32" => 1,
                    "s_lshl2_add_u32" => 2,
                    "s_lshl3_add_u32" => 3,
                    _ => 4,
                };
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let csh = self.b.const_u32(sh);
                let shifted = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[a, csh]);
                let carry_ty = self.b.ty_carry_result();
                let pair = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[shifted, b]);
                let sum = self.b.composite_extract(u32_ty, pair, 0);
                let carry = self.b.composite_extract(u32_ty, pair, 1);
                let left = self.b.const_u32(32 - sh);
                let pushed_out = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[a, left]);
                let over = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[carry, pushed_out]);
                let c = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[over, zero32]);
                self.write_sgpr(dst_code, sum);
                self.write_scc(c);
            }

            "s_and_b32" | "s_or_b32" | "s_xor_b32" | "s_andn2_b32" | "s_orn2_b32"
            | "s_nand_b32" | "s_nor_b32" | "s_xnor_b32" => {
                // Run45 forced-accept (env-gated causality test): preserve the
                // s41 acceptance latch across the 090c/0918 ANDs in Evaluate.
                if dst_code == 41
                    && (self.at == 0x90c || self.at == 0x918)
                    && std::env::var_os("PENGVIN_FORCE_ACCEPT").is_some_and(|v| !v.is_empty() && v != "0")
                {
                    return Ok(());
                }
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let res = self.emit_bitwise_32(name, a, b);
                write32_nz(self, res);
            }
            "s_not_b32" => {
                let a = self.read_op_u32(&src[0]);
                let res = self.b.emit_res(OP_NOT, u32_ty, &[a]);
                write32_nz(self, res);
            }

            "s_and_b64" | "s_or_b64" | "s_xor_b64" | "s_andn2_b64" | "s_orn2_b64"
            | "s_nand_b64" | "s_nor_b64" | "s_xnor_b64" => {
                let a = self.read_op_u64(&src[0]);
                let b = self.read_op_u64(&src[1]);
                let res = self.emit_bitwise_64(name, a, b);
                write64_nz(self, res);
            }
            "s_not_b64" => {
                let a = self.read_op_u64(&src[0]);
                let res = self.b.emit_res(OP_NOT, u64_ty, &[a]);
                write64_nz(self, res);
            }

            "s_and_saveexec_b32"
            | "s_or_saveexec_b32"
            | "s_xor_saveexec_b32"
            | "s_andn2_saveexec_b32"
            | "s_orn2_saveexec_b32"
            | "s_nand_saveexec_b32"
            | "s_nor_saveexec_b32"
            | "s_xnor_saveexec_b32"
            | "s_andn1_saveexec_b32"
            | "s_orn1_saveexec_b32" => {
                let old_exec = self.read_sgpr(126);
                let s0 = self.read_op_u32(&src[0]);
                self.write_sgpr(dst_code, old_exec);
                let new_exec = self.emit_saveexec_32(name, s0, old_exec);
                self.write_sgpr(126, new_exec);
                let nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[new_exec, zero32]);
                self.write_scc(nz);
            }
            "s_and_saveexec_b64"
            | "s_or_saveexec_b64"
            | "s_xor_saveexec_b64"
            | "s_andn2_saveexec_b64"
            | "s_orn2_saveexec_b64"
            | "s_nand_saveexec_b64"
            | "s_nor_saveexec_b64"
            | "s_xnor_saveexec_b64"
            | "s_andn1_saveexec_b64"
            | "s_orn1_saveexec_b64" => {
                let old_exec = self.read_sgpr64(126);
                let s0 = self.read_op_u64(&src[0]);
                self.write_sgpr64(dst_code, old_exec);
                let new_exec = self.emit_saveexec_64(name, s0, old_exec);
                self.write_sgpr64(126, new_exec);
                let nz = self.scc_from_u64_nz(new_exec);
                self.write_scc(nz);
            }
            "s_andn1_wrexec_b32" | "s_andn2_wrexec_b32" => {
                let old_exec = self.read_sgpr(126);
                let s0 = self.read_op_u32(&src[0]);
                let res = if name == "s_andn1_wrexec_b32" {
                    let ns0 = self.b.emit_res(OP_NOT, u32_ty, &[s0]);
                    self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ns0, old_exec])
                } else {
                    let ne = self.b.emit_res(OP_NOT, u32_ty, &[old_exec]);
                    self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s0, ne])
                };
                self.write_sgpr(dst_code, res);
                self.write_sgpr(126, res);
                let nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[res, zero32]);
                self.write_scc(nz);
            }
            "s_andn1_wrexec_b64" | "s_andn2_wrexec_b64" => {
                let old_exec = self.read_sgpr64(126);
                let s0 = self.read_op_u64(&src[0]);
                let res = if name == "s_andn1_wrexec_b64" {
                    let ns0 = self.b.emit_res(OP_NOT, u64_ty, &[s0]);
                    self.b.emit_res(OP_BITWISE_AND, u64_ty, &[ns0, old_exec])
                } else {
                    let ne = self.b.emit_res(OP_NOT, u64_ty, &[old_exec]);
                    self.b.emit_res(OP_BITWISE_AND, u64_ty, &[s0, ne])
                };
                self.write_sgpr64(dst_code, res);
                self.write_sgpr64(126, res);
                let nz = self.scc_from_u64_nz(res);
                self.write_scc(nz);
            }

            "s_wqm_b32" => {
                self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                self.b.add_capability(CAP_GROUP_NON_UNIFORM_QUAD);
                let s0 = self.read_op_u32(&src[0]);
                let bit = self.lane_bit_from_mask(s0, zero32);
                let scope = self.b.const_u32(SCOPE_SUBGROUP);
                let dir_h = self.b.const_u32(0);
                let dir_v = self.b.const_u32(1);
                let h = self.b.emit_res(
                    OP_GROUP_NON_UNIFORM_QUAD_SWAP,
                    bool_ty,
                    &[scope, bit, dir_h],
                );
                let qh = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[bit, h]);
                let v = self.b.emit_res(
                    OP_GROUP_NON_UNIFORM_QUAD_SWAP,
                    bool_ty,
                    &[scope, qh, dir_v],
                );
                let wqm = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[qh, v]);
                let (lo, _) = self.ballot_lane_bool(wqm, false);
                write32_nz(self, lo);
            }
            "s_wqm_b64" => {
                self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                self.b.add_capability(CAP_GROUP_NON_UNIFORM_QUAD);
                let s0 = self.read_op_u64(&src[0]);
                let (lo_in, hi_in) = self.unpack_u64(s0);
                let bit = self.lane_bit_from_mask(lo_in, hi_in);
                let scope = self.b.const_u32(SCOPE_SUBGROUP);
                let dir_h = self.b.const_u32(0);
                let dir_v = self.b.const_u32(1);
                let h = self.b.emit_res(
                    OP_GROUP_NON_UNIFORM_QUAD_SWAP,
                    bool_ty,
                    &[scope, bit, dir_h],
                );
                let qh = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[bit, h]);
                let v = self.b.emit_res(
                    OP_GROUP_NON_UNIFORM_QUAD_SWAP,
                    bool_ty,
                    &[scope, qh, dir_v],
                );
                let wqm = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[qh, v]);
                let (lo, hi) = self.ballot_lane_bool(wqm, false);
                let res = self.pack_u64(lo, hi);
                write64_nz(self, res);
            }
            "s_quadmask_b32" => {
                let s0 = self.read_op_u32(&src[0]);
                let mut acc = zero32;
                let c15 = self.b.const_u32(0xF);
                for q in 0..8u32 {
                    let sh = self.b.const_u32(q * 4);
                    let nib = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[s0, sh]);
                    let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[nib, c15]);
                    let nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[m, zero32]);
                    let bit = self.b.const_u32(1u32 << q);
                    let add = self.b.select(u32_ty, nz, bit, zero32);
                    acc = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[acc, add]);
                }
                write32_nz(self, acc);
            }
            "s_quadmask_b64" => {
                let s0 = self.read_op_u64(&src[0]);
                let mut acc = zero64;
                let c15 = self.b.const_u64(0xF);
                for q in 0..16u64 {
                    let sh = self.b.const_u64(q * 4);
                    let nib = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[s0, sh]);
                    let m = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[nib, c15]);
                    let nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[m, zero64]);
                    let bit = self.b.const_u64(1u64 << q);
                    let add = self.b.select(u64_ty, nz, bit, zero64);
                    acc = self.b.emit_res(OP_BITWISE_OR, u64_ty, &[acc, add]);
                }
                write64_nz(self, acc);
            }

            "s_lshl_b32" | "s_lshr_b32" | "s_ashr_i32" => {
                let a = self.read_op_u32(&src[0]);
                let sh_raw = self.read_op_u32(&src[1]);
                let m31 = self.b.const_u32(31);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sh_raw, m31]);
                let op = match name {
                    "s_lshl_b32" => OP_SHIFT_LEFT_LOGICAL,
                    "s_lshr_b32" => OP_SHIFT_RIGHT_LOGICAL,
                    _ => OP_SHIFT_RIGHT_ARITHMETIC,
                };
                let res = self.b.emit_res(op, u32_ty, &[a, sh]);
                write32_nz(self, res);
            }
            "s_lshl_b64" | "s_lshr_b64" | "s_ashr_i64" => {
                let a = self.read_op_u64(&src[0]);
                let sh_raw = self.read_op_u32(&src[1]);
                let m63 = self.b.const_u32(63);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sh_raw, m63]);
                let op = match name {
                    "s_lshl_b64" => OP_SHIFT_LEFT_LOGICAL,
                    "s_lshr_b64" => OP_SHIFT_RIGHT_LOGICAL,
                    _ => OP_SHIFT_RIGHT_ARITHMETIC,
                };
                let res = self.b.emit_res(op, u64_ty, &[a, sh]);
                write64_nz(self, res);
            }

            "s_bfe_u32" | "s_bfe_i32" => {
                let a = self.read_op_u32(&src[0]);
                let ctrl = self.read_op_u32(&src[1]);
                let m31 = self.b.const_u32(31);
                let c16 = self.b.const_u32(16);
                let m7f = self.b.const_u32(0x7F);
                let c32 = self.b.const_u32(32);
                let right = if name == "s_bfe_i32" { OP_SHIFT_RIGHT_ARITHMETIC } else { OP_SHIFT_RIGHT_LOGICAL };
                let off = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ctrl, m31]);
                let w_sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[ctrl, c16]);
                let width = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w_sh, m7f]);
                let kept = self.b.glsl(u32_ty, GLSL_U_MIN, &[width, c32]);
                let from = self.b.emit_res(right, u32_ty, &[a, off]);
                let above = self.b.emit_res(OP_I_SUB, u32_ty, &[c32, kept]);
                let above = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[above, m31]);
                let up = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[from, above]);
                let ext = self.b.emit_res(right, u32_ty, &[up, above]);
                let is_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[width, zero32]);
                let res = self.b.select(u32_ty, is_zero, zero32, ext);
                write32_nz(self, res);
            }
            "s_bfe_u64" | "s_bfe_i64" => {
                let a = self.read_op_u64(&src[0]);
                let ctrl = self.read_op_u32(&src[1]);
                let m63 = self.b.const_u32(63);
                let c16 = self.b.const_u32(16);
                let m7f = self.b.const_u32(0x7F);
                let off = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ctrl, m63]);
                let w_sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[ctrl, c16]);
                let width = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w_sh, m7f]);
                let c64 = self.b.const_u32(64);
                let w_clamped = self.b.glsl(u32_ty, GLSL_U_MIN, &[width, c64]);
                let rem = self.b.emit_res(OP_I_SUB, u32_ty, &[c64, w_clamped]);
                let sh_left = self.b.emit_res(OP_I_SUB, u32_ty, &[rem, off]);
                let left = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[a, sh_left]);
                let r_op = if name == "s_bfe_i64" {
                    OP_SHIFT_RIGHT_ARITHMETIC
                } else {
                    OP_SHIFT_RIGHT_LOGICAL
                };
                let ext = self.b.emit_res(r_op, u64_ty, &[left, rem]);
                let is_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[width, zero32]);
                let res = self.b.select(u64_ty, is_zero, zero64, ext);
                write64_nz(self, res);
            }
            "s_bfm_b32" => {
                let w_raw = self.read_op_u32(&src[0]);
                let o_raw = self.read_op_u32(&src[1]);
                let m31 = self.b.const_u32(31);
                let w = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w_raw, m31]);
                let o = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[o_raw, m31]);
                let one = self.b.const_u32(1);
                let sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[one, w]);
                let mask = self.b.emit_res(OP_I_SUB, u32_ty, &[sh, one]);
                let res = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[mask, o]);
                self.write_sgpr(dst_code, res);
            }
            "s_bfm_b64" => {
                let w_raw = self.read_op_u32(&src[0]);
                let o_raw = self.read_op_u32(&src[1]);
                let m63 = self.b.const_u32(63);
                let w = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w_raw, m63]);
                let o = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[o_raw, m63]);
                let one = self.b.const_u64(1);
                let sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[one, w]);
                let mask = self.b.emit_res(OP_I_SUB, u64_ty, &[sh, one]);
                let res = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[mask, o]);
                self.write_sgpr64(dst_code, res);
            }
            "s_bitset0_b32" | "s_bitset1_b32" => {
                let bit_raw = self.read_op_u32(&src[0]);
                let old = self.read_sgpr(dst_code);
                let m31 = self.b.const_u32(31);
                let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bit_raw, m31]);
                let one = self.b.const_u32(1);
                let mask = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[one, bit]);
                let res = if name == "s_bitset1_b32" {
                    self.b.emit_res(OP_BITWISE_OR, u32_ty, &[old, mask])
                } else {
                    let inv = self.b.emit_res(OP_NOT, u32_ty, &[mask]);
                    self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, inv])
                };
                self.write_sgpr(dst_code, res);
            }
            "s_bitset0_b64" | "s_bitset1_b64" => {
                let bit_raw = self.read_op_u32(&src[0]);
                let old = self.read_sgpr64(dst_code);
                let m63 = self.b.const_u32(63);
                let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bit_raw, m63]);
                let one = self.b.const_u64(1);
                let mask = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[one, bit]);
                let res = if name == "s_bitset1_b64" {
                    self.b.emit_res(OP_BITWISE_OR, u64_ty, &[old, mask])
                } else {
                    let inv = self.b.emit_res(OP_NOT, u64_ty, &[mask]);
                    self.b.emit_res(OP_BITWISE_AND, u64_ty, &[old, inv])
                };
                self.write_sgpr64(dst_code, res);
            }
            "s_bcnt1_i32_b32" | "s_bcnt0_i32_b32" => {
                let a = self.read_op_u32(&src[0]);
                let v = if name == "s_bcnt0_i32_b32" {
                    self.b.emit_res(OP_NOT, u32_ty, &[a])
                } else {
                    a
                };
                let res = self.b.emit_res(OP_BIT_COUNT, u32_ty, &[v]);
                write32_nz(self, res);
            }
            "s_bcnt1_i32_b64" | "s_bcnt0_i32_b64" => {
                let a = self.read_op_u64(&src[0]);
                let v = if name == "s_bcnt0_i32_b64" {
                    self.b.emit_res(OP_NOT, u64_ty, &[a])
                } else {
                    a
                };
                let (lo, hi) = self.unpack_u64(v);
                let c0 = self.b.emit_res(OP_BIT_COUNT, u32_ty, &[lo]);
                let c1 = self.b.emit_res(OP_BIT_COUNT, u32_ty, &[hi]);
                let res = self.b.emit_res(OP_I_ADD, u32_ty, &[c0, c1]);
                write32_nz(self, res);
            }
            "s_ff1_i32_b32" | "s_ff0_i32_b32" => {
                let a = self.read_op_u32(&src[0]);
                let v = if name == "s_ff0_i32_b32" {
                    self.b.emit_res(OP_NOT, u32_ty, &[a])
                } else {
                    a
                };
                let res = self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[v]);
                self.write_sgpr(dst_code, res);
            }
            // GFX12 requests a 64-lane subgroup for this wave size, so a ballot bit search sees the pair in one operation;
            // paired 32-lane host subgroups would see the low word alone.
            "s_ff1_i32_b64" | "s_ff0_i32_b64" | "s_flbit_i32_b64"
                if self.wave64
                    && self.opts.stage == super::ShaderStage::Compute
                    && self.opts.target.gfx == super::HostGfx::Gfx12
                    && self.opts.target.wave64 == super::Wave64::Native =>
            {
                let a = self.read_op_u64(&src[0]);
                let v = if name == "s_ff0_i32_b64" {
                    self.b.emit_res(OP_NOT, u64_ty, &[a])
                } else {
                    a
                };
                let (lo, hi) = self.unpack_u64(v);
                let zero = self.b.const_u32(0);
                let uvec4_ty = self.b.ty_uvec4();
                let bits = self.b.composite_construct(uvec4_ty, &[lo, hi, zero, zero]);
                self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
                let scope = self.b.const_u32(SCOPE_SUBGROUP);
                let find = if name == "s_flbit_i32_b64" {
                    OP_GROUP_NON_UNIFORM_BALLOT_FIND_MSB
                } else {
                    OP_GROUP_NON_UNIFORM_BALLOT_FIND_LSB
                };
                let at = self.b.emit_res(find, u32_ty, &[scope, bits]);
                let at = if name == "s_flbit_i32_b64" {
                    let c63 = self.b.const_u32(63);
                    self.b.emit_res(OP_I_SUB, u32_ty, &[c63, at])
                } else {
                    at
                };
                // No bit set: the find is undefined, the console's answer -1.
                let zero64 = self.b.const_u64(0);
                let none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[v, zero64]);
                let neg1 = self.b.const_u32(u32::MAX);
                let res = self.b.select(u32_ty, none, neg1, at);
                self.write_sgpr(dst_code, res);
            }
            "s_ff1_i32_b64" | "s_ff0_i32_b64" => {
                let a = self.read_op_u64(&src[0]);
                let v = if name == "s_ff0_i32_b64" {
                    self.b.emit_res(OP_NOT, u64_ty, &[a])
                } else {
                    a
                };
                let (lo, hi) = self.unpack_u64(v);
                let l0 = self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[lo]);
                let l1 = self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[hi]);
                let c32 = self.b.const_u32(32);
                let neg1 = self.b.const_u32(u32::MAX);
                let hi_is_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[l1, neg1]);
                let l1_plus = self.b.emit_res(OP_I_ADD, u32_ty, &[l1, c32]);
                let hi_res = self.b.select(u32_ty, hi_is_none, neg1, l1_plus);
                let lo_is_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[l0, neg1]);
                let res = self.b.select(u32_ty, lo_is_none, hi_res, l0);
                self.write_sgpr(dst_code, res);
            }
            "s_flbit_i32_b32" => {
                let a = self.read_op_u32(&src[0]);
                let msb = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[a]);
                let c31 = self.b.const_u32(31);
                let neg1 = self.b.const_u32(u32::MAX);
                let clz = self.b.emit_res(OP_I_SUB, u32_ty, &[c31, msb]);
                let is_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[msb, neg1]);
                let res = self.b.select(u32_ty, is_none, neg1, clz);
                self.write_sgpr(dst_code, res);
            }
            "s_flbit_i32_b64" => {
                let a = self.read_op_u64(&src[0]);
                let (lo, hi) = self.unpack_u64(a);
                let m_hi = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[hi]);
                let m_lo = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[lo]);
                let c31 = self.b.const_u32(31);
                let c63 = self.b.const_u32(63);
                let neg1 = self.b.const_u32(u32::MAX);
                let clz_hi = self.b.emit_res(OP_I_SUB, u32_ty, &[c31, m_hi]);
                let clz_lo = self.b.emit_res(OP_I_SUB, u32_ty, &[c63, m_lo]);
                let lo_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[m_lo, neg1]);
                let lo_res = self.b.select(u32_ty, lo_none, neg1, clz_lo);
                let hi_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[m_hi, neg1]);
                let res = self.b.select(u32_ty, hi_none, lo_res, clz_hi);
                self.write_sgpr(dst_code, res);
            }
            "s_flbit_i32" => {
                let a = self.read_op_u32(&src[0]);
                let msb = self.b.glsl(u32_ty, GLSL_FIND_S_MSB, &[a]);
                let c31 = self.b.const_u32(31);
                let neg1 = self.b.const_u32(u32::MAX);
                let clz = self.b.emit_res(OP_I_SUB, u32_ty, &[c31, msb]);
                let is_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[msb, neg1]);
                let res = self.b.select(u32_ty, is_none, neg1, clz);
                self.write_sgpr(dst_code, res);
            }
            "s_flbit_i32_i64" => {
                let a = self.read_op_u64(&src[0]);
                let (lo, hi) = self.unpack_u64(a);
                let c31 = self.b.const_u32(31);
                let sign = self.b.emit_res(OP_SHIFT_RIGHT_ARITHMETIC, u32_ty, &[hi, c31]);
                let hi_x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[hi, sign]);
                let lo_x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[lo, sign]);
                let m_hi = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[hi_x]);
                let m_lo = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[lo_x]);
                let c63 = self.b.const_u32(63);
                let neg1 = self.b.const_u32(u32::MAX);
                let clz_hi = self.b.emit_res(OP_I_SUB, u32_ty, &[c31, m_hi]);
                let clz_lo = self.b.emit_res(OP_I_SUB, u32_ty, &[c63, m_lo]);
                let lo_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[m_lo, neg1]);
                let lo_res = self.b.select(u32_ty, lo_none, neg1, clz_lo);
                let hi_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[m_hi, neg1]);
                let res = self.b.select(u32_ty, hi_none, lo_res, clz_hi);
                self.write_sgpr(dst_code, res);
            }
            "s_brev_b32" => {
                let a = self.read_op_u32(&src[0]);
                let res = self.b.emit_res(OP_BIT_REVERSE, u32_ty, &[a]);
                self.write_sgpr(dst_code, res);
            }
            "s_brev_b64" => {
                let a = self.read_op_u64(&src[0]);
                let (lo, hi) = self.unpack_u64(a);
                let r_hi = self.b.emit_res(OP_BIT_REVERSE, u32_ty, &[lo]);
                let r_lo = self.b.emit_res(OP_BIT_REVERSE, u32_ty, &[hi]);
                let res = self.pack_u64(r_lo, r_hi);
                self.write_sgpr64(dst_code, res);
            }
            "s_sext_i32_i8" => {
                let a = self.read_op_u32(&src[0]);
                let c8 = self.b.const_u32(8);
                let res = self
                    .b
                    .emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[a, zero32, c8]);
                self.write_sgpr(dst_code, res);
            }
            "s_sext_i32_i16" => {
                let a = self.read_op_u32(&src[0]);
                let c16 = self.b.const_u32(16);
                let res = self
                    .b
                    .emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[a, zero32, c16]);
                self.write_sgpr(dst_code, res);
            }
            "s_bitreplicate_b64_b32" => {
                let a = self.read_op_u32(&src[0]);
                let mut acc = zero64;
                let one32 = self.b.const_u32(1);
                for i in 0..32u64 {
                    let sh = self.b.const_u32(i as u32);
                    let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[a, sh]);
                    let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[shifted, one32]);
                    let is_set = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bit, zero32]);
                    let pair = self.b.const_u64(3u64 << (2 * i));
                    let add = self.b.select(u64_ty, is_set, pair, zero64);
                    acc = self.b.emit_res(OP_BITWISE_OR, u64_ty, &[acc, add]);
                }
                self.write_sgpr64(dst_code, acc);
            }
            "s_pack_ll_b32_b16" | "s_pack_lh_b32_b16" | "s_pack_hh_b32_b16" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let m16 = self.b.const_u32(0xFFFF);
                let c16 = self.b.const_u32(16);
                let lo = if name == "s_pack_hh_b32_b16" {
                    self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[a, c16])
                } else {
                    self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, m16])
                };
                let hi = if name == "s_pack_ll_b32_b16" {
                    self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[b, c16])
                } else {
                    let mask_hi = self.b.const_u32(0xFFFF_0000);
                    self.b.emit_res(OP_BITWISE_AND, u32_ty, &[b, mask_hi])
                };
                let res = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[lo, hi]);
                self.write_sgpr(dst_code, res);
            }

            "s_cmp_eq_i32" | "s_cmp_eq_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let c = self.b.emit_res(OP_I_EQUAL, bool_ty, &[a, b]);
                self.write_scc(c);
            }
            "s_cmp_lg_i32" | "s_cmp_lg_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let c = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[a, b]);
                self.write_scc(c);
            }
            "s_cmp_gt_i32" | "s_cmp_ge_i32" | "s_cmp_lt_i32" | "s_cmp_le_i32"
            | "s_cmp_gt_u32" | "s_cmp_ge_u32" | "s_cmp_lt_u32" | "s_cmp_le_u32" => {
                let a = self.read_op_u32(&src[0]);
                let b = self.read_op_u32(&src[1]);
                let op = match name {
                    "s_cmp_gt_i32" => OP_S_GREATER_THAN,
                    "s_cmp_ge_i32" => OP_S_GREATER_THAN_EQUAL,
                    "s_cmp_lt_i32" => OP_S_LESS_THAN,
                    "s_cmp_le_i32" => OP_S_LESS_THAN_EQUAL,
                    "s_cmp_gt_u32" => OP_U_GREATER_THAN,
                    "s_cmp_ge_u32" => OP_U_GREATER_THAN_EQUAL,
                    "s_cmp_lt_u32" => OP_U_LESS_THAN,
                    _ => OP_U_LESS_THAN_EQUAL,
                };
                let c = self.b.emit_res(op, bool_ty, &[a, b]);
                self.write_scc(c);
            }
            "s_cmp_eq_u64" | "s_cmp_lg_u64" => {
                let a = self.read_op_u64(&src[0]);
                let b = self.read_op_u64(&src[1]);
                let op = if name == "s_cmp_eq_u64" {
                    OP_I_EQUAL
                } else {
                    OP_I_NOT_EQUAL
                };
                let c = self.b.emit_res(op, bool_ty, &[a, b]);
                self.write_scc(c);
            }
            "s_cmpk_eq_i32" | "s_cmpk_lg_i32" | "s_cmpk_gt_i32" | "s_cmpk_ge_i32"
            | "s_cmpk_lt_i32" | "s_cmpk_le_i32" | "s_cmpk_eq_u32" | "s_cmpk_lg_u32"
            | "s_cmpk_gt_u32" | "s_cmpk_ge_u32" | "s_cmpk_lt_u32" | "s_cmpk_le_u32" => {
                let a = self.read_op_u32(&src[0]);
                let raw_imm = imm.unwrap_or(0);
                let b = if name.ends_with("_i32") {
                    self.b.const_u32(i32::from(raw_imm as i16) as u32)
                } else {
                    self.b.const_u32(u32::from(raw_imm))
                };
                let op = match name {
                    "s_cmpk_eq_i32" | "s_cmpk_eq_u32" => OP_I_EQUAL,
                    "s_cmpk_lg_i32" | "s_cmpk_lg_u32" => OP_I_NOT_EQUAL,
                    "s_cmpk_gt_i32" => OP_S_GREATER_THAN,
                    "s_cmpk_ge_i32" => OP_S_GREATER_THAN_EQUAL,
                    "s_cmpk_lt_i32" => OP_S_LESS_THAN,
                    "s_cmpk_le_i32" => OP_S_LESS_THAN_EQUAL,
                    "s_cmpk_gt_u32" => OP_U_GREATER_THAN,
                    "s_cmpk_ge_u32" => OP_U_GREATER_THAN_EQUAL,
                    "s_cmpk_lt_u32" => OP_U_LESS_THAN,
                    _ => OP_U_LESS_THAN_EQUAL,
                };
                let c = self.b.emit_res(op, bool_ty, &[a, b]);
                self.write_scc(c);
            }
            "s_bitcmp0_b32" | "s_bitcmp1_b32" => {
                let a = self.read_op_u32(&src[0]);
                let bit_raw = self.read_op_u32(&src[1]);
                let m31 = self.b.const_u32(31);
                let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bit_raw, m31]);
                let sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[a, bit]);
                let one = self.b.const_u32(1);
                let v = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sh, one]);
                let op = if name == "s_bitcmp1_b32" {
                    OP_I_NOT_EQUAL
                } else {
                    OP_I_EQUAL
                };
                let c = self.b.emit_res(op, bool_ty, &[v, zero32]);
                self.write_scc(c);
            }
            "s_bitcmp0_b64" | "s_bitcmp1_b64" => {
                let a = self.read_op_u64(&src[0]);
                let bit_raw = self.read_op_u32(&src[1]);
                let m63 = self.b.const_u32(63);
                let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bit_raw, m63]);
                let sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[a, bit]);
                let one = self.b.const_u64(1);
                let v = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[sh, one]);
                let op = if name == "s_bitcmp1_b64" {
                    OP_I_NOT_EQUAL
                } else {
                    OP_I_EQUAL
                };
                let c = self.b.emit_res(op, bool_ty, &[v, zero64]);
                self.write_scc(c);
            }

            "s_getpc_b64" => {
                let pc = (inst.offset + 4) as u64;
                let v = self.b.const_u64(pc);
                self.write_sgpr64(dst_code, v);
            }
            "s_swappc_b64" => {
                let pc = (inst.offset + 4) as u64;
                let v = self.b.const_u64(pc);
                self.write_sgpr64(dst_code, v);
                self.invalidate_cache();
            }
            "s_getreg_b32" => {
                self.write_sgpr(dst_code, zero32);
            }
            "s_setreg_imm32_b32" => {
                let field = imm.unwrap_or(0);
                let (id, at, size) = (field & 0x3F, u32::from(field >> 6 & 0x1F), u32::from(field >> 11) + 1);
                let value = inst.words.get(1).copied().unwrap_or(0);
                if self.half_by_variable && id == 1 && at < 4 && at + size > 2 {
                    let (mut keep, mut set) = (0u32, 0u32);
                    for bit in 2..4 {
                        if bit >= at && bit < at + size {
                            set |= (value >> (bit - at) & 1) << (bit - 2);
                        } else {
                            keep |= 1 << (bit - 2);
                        }
                    }
                    let u32_ty = self.b.ty_u32();
                    let var = self.round_half_var();
                    let old = self.b.load(u32_ty, var);
                    let keep = self.b.const_u32(keep);
                    let set = self.b.const_u32(set);
                    let kept = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, keep]);
                    let new = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[kept, set]);
                    self.b.store(var, new);
                }
            }
            "s_setreg_b32" => {
                let field = imm.unwrap_or(0);
                let (id, at, size) = (field & 0x3F, u32::from(field >> 6 & 0x1F), u32::from(field >> 11) + 1);
                if self.half_by_variable && id == 1 && at < 4 && at + size > 2 {
                    let written = (2..4).filter(|&bit| bit >= at && bit < at + size).fold(0u32, |m, bit| m | 1 << (bit - 2));
                    let u32_ty = self.b.ty_u32();
                    let value = self.read_op_u32(&src[0]);
                    let by = self.b.const_u32(at.abs_diff(2));
                    let placed = self.b.emit_res(if at <= 2 { OP_SHIFT_RIGHT_LOGICAL } else { OP_SHIFT_LEFT_LOGICAL }, u32_ty, &[value, by]);
                    let var = self.round_half_var();
                    let old = self.b.load(u32_ty, var);
                    let keep = self.b.const_u32(!written & 3);
                    let written = self.b.const_u32(written);
                    let kept = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, keep]);
                    let set = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[placed, written]);
                    let new = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[kept, set]);
                    self.b.store(var, new);
                }
            }
            "s_version"
            | "s_waitcnt_vscnt"
            | "s_waitcnt_vmcnt"
            | "s_waitcnt_expcnt"
            | "s_waitcnt_lgkmcnt"
            | "s_subvector_loop_begin"
            | "s_subvector_loop_end"
            | "s_set_gpr_idx_idx"
            | "s_set_gpr_idx_on"
            | "s_set_gpr_idx_off"
            | "s_set_gpr_idx_mode" => {
            }
            _ => {
                return Err(SpirvError::UnsupportedOpcode {
                    offset: inst.offset,
                    opcode: name.to_string(),
                });
            }
        }
        if let Some(res_b) = propagated_bool {
            self.lane_bool_cache.insert(dst_code, res_b);
        }
        Ok(())
    }

    fn emit_bitwise_32(&mut self, name: &str, a: u32, b: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        match name {
            "s_and_b32" => self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, b]),
            "s_or_b32" => self.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]),
            "s_xor_b32" => self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]),
            "s_andn2_b32" => {
                let nb = self.b.emit_res(OP_NOT, u32_ty, &[b]);
                self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, nb])
            }
            "s_orn2_b32" => {
                let nb = self.b.emit_res(OP_NOT, u32_ty, &[b]);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, nb])
            }
            "s_nand_b32" => {
                let x = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, b]);
                self.b.emit_res(OP_NOT, u32_ty, &[x])
            }
            "s_nor_b32" => {
                let x = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]);
                self.b.emit_res(OP_NOT, u32_ty, &[x])
            }
            _ => {
                let x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
                self.b.emit_res(OP_NOT, u32_ty, &[x])
            }
        }
    }

    fn emit_bitwise_64(&mut self, name: &str, a: u32, b: u32) -> u32 {
        let u64_ty = self.b.ty_u64();
        match name {
            "s_and_b64" => self.b.emit_res(OP_BITWISE_AND, u64_ty, &[a, b]),
            "s_or_b64" => self.b.emit_res(OP_BITWISE_OR, u64_ty, &[a, b]),
            "s_xor_b64" => self.b.emit_res(OP_BITWISE_XOR, u64_ty, &[a, b]),
            "s_andn2_b64" => {
                let nb = self.b.emit_res(OP_NOT, u64_ty, &[b]);
                self.b.emit_res(OP_BITWISE_AND, u64_ty, &[a, nb])
            }
            "s_orn2_b64" => {
                let nb = self.b.emit_res(OP_NOT, u64_ty, &[b]);
                self.b.emit_res(OP_BITWISE_OR, u64_ty, &[a, nb])
            }
            "s_nand_b64" => {
                let x = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[a, b]);
                self.b.emit_res(OP_NOT, u64_ty, &[x])
            }
            "s_nor_b64" => {
                let x = self.b.emit_res(OP_BITWISE_OR, u64_ty, &[a, b]);
                self.b.emit_res(OP_NOT, u64_ty, &[x])
            }
            _ => {
                let x = self.b.emit_res(OP_BITWISE_XOR, u64_ty, &[a, b]);
                self.b.emit_res(OP_NOT, u64_ty, &[x])
            }
        }
    }

    fn emit_saveexec_32(&mut self, name: &str, s0: u32, exec: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        match name {
            "s_and_saveexec_b32" => self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s0, exec]),
            "s_or_saveexec_b32" => self.b.emit_res(OP_BITWISE_OR, u32_ty, &[s0, exec]),
            "s_xor_saveexec_b32" => self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[s0, exec]),
            "s_andn2_saveexec_b32" => {
                let ne = self.b.emit_res(OP_NOT, u32_ty, &[exec]);
                self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s0, ne])
            }
            "s_orn2_saveexec_b32" => {
                let ne = self.b.emit_res(OP_NOT, u32_ty, &[exec]);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[s0, ne])
            }
            "s_nand_saveexec_b32" => {
                let x = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s0, exec]);
                self.b.emit_res(OP_NOT, u32_ty, &[x])
            }
            "s_nor_saveexec_b32" => {
                let x = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[s0, exec]);
                self.b.emit_res(OP_NOT, u32_ty, &[x])
            }
            "s_xnor_saveexec_b32" => {
                let x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[s0, exec]);
                self.b.emit_res(OP_NOT, u32_ty, &[x])
            }
            "s_andn1_saveexec_b32" => {
                let ns = self.b.emit_res(OP_NOT, u32_ty, &[s0]);
                self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ns, exec])
            }
            _ => {
                let ns = self.b.emit_res(OP_NOT, u32_ty, &[s0]);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[ns, exec])
            }
        }
    }

    fn emit_saveexec_64(&mut self, name: &str, s0: u32, exec: u32) -> u32 {
        let u64_ty = self.b.ty_u64();
        match name {
            "s_and_saveexec_b64" => self.b.emit_res(OP_BITWISE_AND, u64_ty, &[s0, exec]),
            "s_or_saveexec_b64" => self.b.emit_res(OP_BITWISE_OR, u64_ty, &[s0, exec]),
            "s_xor_saveexec_b64" => self.b.emit_res(OP_BITWISE_XOR, u64_ty, &[s0, exec]),
            "s_andn2_saveexec_b64" => {
                let ne = self.b.emit_res(OP_NOT, u64_ty, &[exec]);
                self.b.emit_res(OP_BITWISE_AND, u64_ty, &[s0, ne])
            }
            "s_orn2_saveexec_b64" => {
                let ne = self.b.emit_res(OP_NOT, u64_ty, &[exec]);
                self.b.emit_res(OP_BITWISE_OR, u64_ty, &[s0, ne])
            }
            "s_nand_saveexec_b64" => {
                let x = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[s0, exec]);
                self.b.emit_res(OP_NOT, u64_ty, &[x])
            }
            "s_nor_saveexec_b64" => {
                let x = self.b.emit_res(OP_BITWISE_OR, u64_ty, &[s0, exec]);
                self.b.emit_res(OP_NOT, u64_ty, &[x])
            }
            "s_xnor_saveexec_b64" => {
                let x = self.b.emit_res(OP_BITWISE_XOR, u64_ty, &[s0, exec]);
                self.b.emit_res(OP_NOT, u64_ty, &[x])
            }
            "s_andn1_saveexec_b64" => {
                let ns = self.b.emit_res(OP_NOT, u64_ty, &[s0]);
                self.b.emit_res(OP_BITWISE_AND, u64_ty, &[ns, exec])
            }
            _ => {
                let ns = self.b.emit_res(OP_NOT, u64_ty, &[s0]);
                self.b.emit_res(OP_BITWISE_OR, u64_ty, &[ns, exec])
            }
        }
    }

    pub(crate) fn lower_sopp(
        &mut self,
        inst: &Instruction,
        name: &str,
        imm: u16,
    ) -> Result<(), SpirvError> {
        match name {
            "s_round_mode" if !self.half_by_variable => {}
            "s_round_mode" => {
                let var = self.round_half_var();
                let mode = self.b.const_u32(u32::from(imm >> 2 & 3));
                self.b.store(var, mode);
            }
            "s_barrier" if self.barriers_left_out.contains(&inst.offset) => {}
            "s_barrier" => {
                assert!(
                    self.w64_hoist.is_none(),
                    "s_barrier inside a UniformW64Plan HoistedYieldIf arm"
                );
                self.w64_lds_written = false;
                self.w64_lds_read = false;
                if self.w64.coop.is_some() {
                    self.coop_yield(true);
                } else {
                    let wg = self.b.const_u32(SCOPE_WORKGROUP);
                    let sem = self
                        .b
                        .const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY | self.resource_barrier_memory);
                    self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem]);
                }
            }
            "s_sendmsg" | "s_sendmsghalt" => {
                let msg = imm & 0xF;
                if msg == 9 || msg == 10 {
                    self.emit_mesh_set_outputs();
                } else if msg == 2 && self.opts.stage == super::ShaderStage::Geometry {
                    let op = (imm >> 4) & 3;
                    if op == 2 || op == 3 {
                        self.b.emit(OP_EMIT_VERTEX, &[]);
                    }
                    if op == 1 || op == 3 {
                        self.b.emit(OP_END_PRIMITIVE, &[]);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn arena_scalar_words(&mut self, base_va: u32, total: u32, limit: u32, dwords: u8) -> Vec<u32> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let dword = self.b.const_u64(4);
        let bytes = self.b.const_u64(4 * u64::from(dwords));
        let first = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, total]);
        let end = self.b.emit_res(OP_I_ADD, u64_ty, &[total, bytes]);
        let whole = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[end, limit]);
        let wide = self.b.alloc_id();
        let tail = self.b.alloc_id();
        let done = self.b.alloc_id();
        let array_ty = self.b.ty_array(u32_ty, u32::from(dwords));
        let empty = self.b.const_null(array_ty);
        let results = self.b.local_var(array_ty);
        self.b.selection_merge(done);
        self.b.branch_cond(whole, wide, tail);

        self.b.label(wide);
        self.invalidate_cache();
        let values = self.load_words(first, usize::from(dwords), true);
        let values = self.b.composite_construct(array_ty, &values);
        self.b.store(results, values);
        self.b.branch(done);

        self.b.label(tail);
        self.invalidate_cache();
        self.b.store(results, empty);
        let index = self.b.temp_var(u32_ty, zero);
        let header = self.b.alloc_id();
        let read = self.b.alloc_id();
        let next = self.b.alloc_id();
        let tail_done = self.b.alloc_id();
        self.b.branch(header);
        self.b.label(header);
        let k = self.b.load(u32_ty, index);
        let k64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[k]);
        let delta = self.b.emit_res(OP_I_MUL, u64_ty, &[k64, dword]);
        let off = self.b.emit_res(OP_I_ADD, u64_ty, &[total, delta]);
        let end = self.b.emit_res(OP_I_ADD, u64_ty, &[off, dword]);
        let in_bounds = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[end, limit]);
        self.b.loop_merge(tail_done, next);
        self.b.branch_cond(in_bounds, read, tail_done);
        self.b.label(read);
        let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, off]);
        let value = self.scalar_load_u32(addr);
        let word_ptr = self.b.ty_ptr(SC_FUNCTION, u32_ty);
        let dest = self.b.access_chain(word_ptr, results, &[k]);
        self.b.store(dest, value);
        self.b.branch(next);
        self.b.label(next);
        let one = self.b.const_u32(1);
        let k_next = self.b.emit_res(OP_I_ADD, u32_ty, &[k, one]);
        self.b.store(index, k_next);
        self.b.branch(header);
        self.b.label(tail_done);
        self.b.branch(done);
        self.b.label(done);
        self.invalidate_cache();
        let mut vals = Vec::with_capacity(usize::from(dwords));
        for k in 0..dwords {
            let slot = self.b.const_u32(u32::from(k));
            let source = self.b.access_chain(word_ptr, results, &[slot]);
            vals.push(self.b.load(u32_ty, source));
        }
        vals
    }

    pub(crate) fn lower_smem(
        &mut self,
        inst: &Instruction,
        name: &str,
        data: Option<Operand>,
        base: Operand,
        offset: i32,
        soffset: Operand,
    ) -> Result<(), SpirvError> {
        if matches!(
            name,
            "s_gl1_inv" | "s_dcache_inv" | "s_dcache_wb" | "s_atc_probe" | "s_atc_probe_buffer"
        ) || name.starts_with("s_dcache_discard")
        {
            return Ok(());
        }
        if matches!(name, "s_memtime" | "s_memrealtime") {
            if let Some(Operand::Scalar { code, .. }) = data {
                self.b.add_capability(CAP_SHADER_CLOCK_KHR);
                self.b.add_extension("SPV_KHR_shader_clock");
                let scope = self.b.const_u32(if name == "s_memtime" {
                    SCOPE_SUBGROUP
                } else {
                    SCOPE_DEVICE
                });
                let u64_ty = self.b.ty_u64();
                let clock = self.b.emit_res(OP_READ_CLOCK_KHR, u64_ty, &[scope]);
                self.write_sgpr64(code, clock);
            }
            return Ok(());
        }

        let Some(Operand::Scalar { code: dst_code, dwords }) = data else {
            return Ok(());
        };
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();

        if name.starts_with("s_buffer_") {
            if name.starts_with("s_buffer_load_dword")
                && let Some(&slot) = self.table_cbv.buffer_loads.get(&inst.offset)
                && let Some(words) = self.load_table_cbv_words(slot, (offset as u32) & !3, dwords)
            {
                for (k, res) in words.into_iter().enumerate() {
                    self.write_sgpr(dst_code.saturating_add(k as u8), res);
                }
                return Ok(());
            }

            let Operand::Scalar { code: rsrc_code, .. } = base else {
                return Err(SpirvError::UnsupportedOpcode {
                    offset: inst.offset,
                    opcode: name.to_string(),
                });
            };

            let is_store = name.starts_with("s_buffer_store_");
            let is_atomic = name.starts_with("s_buffer_atomic_");

            if is_store || is_atomic {
                let soff = self.read_op_u32(&soffset);
                let imm_off = self.b.const_u32(offset as u32);
                let total_off_32 = self.b.emit_res(OP_I_ADD, u32_ty, &[soff, imm_off]);
                let w0 = self.read_sgpr(rsrc_code);
                let w1 = self.read_sgpr(rsrc_code.saturating_add(1));
                let num_records = self.read_sgpr(rsrc_code.saturating_add(2));
                let mask16 = self.b.const_u32(0xFFFF);
                let hi16 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, mask16]);
                let base_va = self.pack_u64(w0, hi16);

                if is_atomic {
                    let off64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[total_off_32]);
                    let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, off64]);
                    self.lower_smem_atomic(name, dst_code, addr, dwords)?;
                    return Ok(());
                }

                let c16 = self.b.const_u32(16);
                let mask14 = self.b.const_u32(0x3FFF);
                let stride_sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[w1, c16]);
                let stride = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[stride_sh, mask14]);
                let zero32 = self.b.const_u32(0);
                let unstrided = self.b.emit_res(OP_I_EQUAL, bool_ty, &[stride, zero32]);
                let wide_ty = self.b.ty_carry_result();
                let scaled = self.b.emit_res(OP_U_MUL_EXTENDED, wide_ty, &[num_records, stride]);
                let scaled_lo = self.b.composite_extract(u32_ty, scaled, 0);
                let scaled_hi = self.b.composite_extract(u32_ty, scaled, 1);
                let limit = self.b.select(u32_ty, unstrided, num_records, scaled_lo);
                let huge = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[scaled_hi, zero32]);
                let below = |ctx: &mut Self, off: u32| -> u32 {
                    let lt = ctx.b.emit_res(OP_U_LESS_THAN, bool_ty, &[off, limit]);
                    ctx.b.emit_res(OP_LOGICAL_OR, bool_ty, &[huge, lt])
                };
                for k in 0..dwords {
                    let val = self.read_sgpr(dst_code.saturating_add(k));
                    let k_off = self.b.const_u32(u32::from(k) * 4);
                    let off = self.b.emit_res(OP_I_ADD, u32_ty, &[total_off_32, k_off]);
                    let off64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[off]);
                    let addr = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, off64]);
                    let in_bounds = below(self, off);
                    let then_lbl = self.b.alloc_id();
                    let merge_lbl = self.b.alloc_id();
                    self.b.selection_merge(merge_lbl);
                    self.b.branch_cond(in_bounds, then_lbl, merge_lbl);
                    self.b.label(then_lbl);
                    self.phys_store_u32(addr, val);
                    self.b.branch(merge_lbl);
                    self.b.label(merge_lbl);
                    self.invalidate_cache();
                }
                return Ok(());
            }

            let mut card = Vec::new();
            if self.native_buffers() {
                let w0 = self.read_sgpr(rsrc_code);
                let w1 = self.read_sgpr(rsrc_code.saturating_add(1));
                let num_records = self.read_sgpr(rsrc_code.saturating_add(2));
                let zero = self.b.const_u32(0);
                let const_soff = match soffset {
                    Operand::Const(125) | Operand::Scalar { code: 125, .. } => Some(0u32),
                    Operand::Const(c) => super::lower::inline_const(c),
                    Operand::Literal(v) => Some(v),
                    _ => None,
                };
                let imm_aligned = (offset as u32) & !3;
                let small_imm = offset >= 0 && imm_aligned <= 0x00FF_FFC0;
                let (desc, dynamic_soff, base_off) = if let Some(s) = const_soff
                    && offset >= 0
                    && let Some(total_const) = (s & !3).checked_add(imm_aligned)
                    && total_const <= 0x00FF_FFC0
                {
                    (self.native_scalar_vsharp(w0, w1, num_records), None, total_const)
                } else {
                    let soff = self.read_op_u32(&soffset);
                    if small_imm {
                        // The card bounds soffset + offset against the title's V# as the console does
                        // (vk::instructions::scalar_buffer_loads_end_where_the_console_bounds_them).
                        let aligned = self.b.const_u32(!3);
                        let soff_dwords = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[soff, aligned]);
                        (self.native_scalar_vsharp(w0, w1, num_records), Some(soff_dwords), imm_aligned)
                    } else {
                        let aligned = self.b.const_u32(!3);
                        let soff_dwords = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[soff, aligned]);
                        let vsharp = self.decode_sbuffer_vsharp([w0, w1, num_records]);
                        let (start_lo, start_hi, records) =
                            self.scalar_window_in_halves(vsharp, soff_dwords, imm_aligned);
                        (self.native_scalar_vsharp(start_lo, start_hi, records), None, 0)
                    }
                };
                let mut flags = RAW_DESC_DIM_BUFFER | RAW_DESC_FLAG_SCALAR;
                if self.coherent {
                    flags |= RAW_DESC_FLAG_COHERENT;
                }
                for first in (0..usize::from(dwords)).step_by(4) {
                    let n = (usize::from(dwords) - first).min(4);
                    // The console's scalar loads are 1, 2, 4, 8 or 16 dwords; three in one load is GFX12-only,
                    // and the driver's compiler makes it four on an older host, reading a dword past what was asked.
                    debug_assert!(n != 3, "a scalar buffer load of three dwords");
                    let at = base_off + 4 * first as u32;
                    let (off, base) = match dynamic_soff {
                        Some(soff) => (soff, at),
                        None => (self.b.const_u32(at), 0),
                    };
                    let loaded = self.native_load(flags, desc, [zero, off, zero], base, n);
                    if self.opts.card_check.is_some() {
                        card.extend(loaded);
                        continue;
                    }
                    for (k, v) in loaded.into_iter().enumerate() {
                        self.write_sgpr(dst_code.saturating_add((first + k) as u8), v);
                    }
                }
                if self.opts.card_check.is_none() {
                    return Ok(());
                }
            }

            let soff = self.read_op_u32(&soffset);
            let imm_off = self.b.const_u32(offset as u32);
            let total_off_32 = self.b.emit_res(OP_I_ADD, u32_ty, &[soff, imm_off]);
            let w0 = self.read_sgpr(rsrc_code);
            let w1 = self.read_sgpr(rsrc_code.saturating_add(1));
            let num_records = self.read_sgpr(rsrc_code.saturating_add(2));
            let vsharp = self.decode_sbuffer_vsharp([w0, w1, num_records]);
            let aligned = self.b.const_u32(!3);
            let base_va = self.pack_u64(vsharp.base_lo, vsharp.hi16);
            let soff_dwords = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[soff, aligned]);
            let soff64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[soff_dwords]);
            let imm = self.b.const_u64(u64::from(offset as u32 & !3));
            let total = self.b.emit_res(OP_I_ADD, u64_ty, &[soff64, imm]);
            let bytes = self.b.emit_res(OP_U_CONVERT, u64_ty, &[num_records]);
            let strided_bytes = self.pack_u64(vsharp.scaled_lo, vsharp.scaled_hi);
            let limit = self.b.select(u64_ty, vsharp.unstrided, bytes, strided_bytes);
            let dword = self.b.const_u64(4);
            let offset_at = |ctx: &mut Self, k: u8| -> (u32, u32) {
                let delta = ctx.b.const_u64(4 * u64::from(k));
                let off = ctx.b.emit_res(OP_I_ADD, u64_ty, &[total, delta]);
                let addr = ctx.b.emit_res(OP_I_ADD, u64_ty, &[base_va, off]);
                (off, addr)
            };
            let below = |ctx: &mut Self, off: u32| -> u32 {
                let end = ctx.b.emit_res(OP_I_ADD, u64_ty, &[off, dword]);
                ctx.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[end, limit])
            };

            let zero = self.b.const_u32(0);
            let full: Vec<u32> = if dwords >= 4 && self.reads_cannot_fault() {
                self.arena_scalar_words(base_va, total, limit, dwords)
            } else if self.code_space {
                let (first_off, first) = offset_at(self, 0);
                let nowhere = self.b.const_u64(0);
                let mut vals = Vec::with_capacity(usize::from(dwords));
                for k in 0..dwords {
                    let (off, addr) = if k == 0 { (first_off, first) } else { offset_at(self, k) };
                    let in_bounds = below(self, off);
                    let at = self.b.select(u64_ty, in_bounds, addr, nowhere);
                    let value = self.scalar_load_u32(at);
                    vals.push(self.b.select(u32_ty, in_bounds, value, zero));
                }
                vals
            } else {
                let (first_off, first) = offset_at(self, 0);
                let wide = if dwords > 1 {
                    let (last_off, _) = offset_at(self, dwords - 1);
                    let whole = below(self, last_off);
                    let wide_lbl = self.b.alloc_id();
                    let parts_lbl = self.b.alloc_id();
                    let done_lbl = self.b.alloc_id();
                    self.b.selection_merge(done_lbl);
                    self.b.branch_cond(whole, wide_lbl, parts_lbl);
                    self.b.label(wide_lbl);
                    self.invalidate_cache();
                    let wide_vals = self.load_words(first, usize::from(dwords), true);
                    let wide_end = self.b.current_label();
                    self.b.branch(done_lbl);
                    self.b.label(parts_lbl);
                    self.invalidate_cache();
                    Some((done_lbl, wide_end, wide_vals))
                } else {
                    None
                };
                let mut part_vals = Vec::with_capacity(usize::from(dwords));
                for k in 0..dwords {
                    let (off, addr) = if k == 0 { (first_off, first) } else { offset_at(self, k) };
                    let in_bounds = below(self, off);
                    let before_lbl = self.b.current_label();
                    let then_lbl = self.b.alloc_id();
                    let next_lbl = self.b.alloc_id();
                    self.b.selection_merge(next_lbl);
                    self.b.branch_cond(in_bounds, then_lbl, next_lbl);
                    self.b.label(then_lbl);
                    let v = self.scalar_load_u32(addr);
                    let then_end = self.b.current_label();
                    self.b.branch(next_lbl);
                    self.b.label(next_lbl);
                    part_vals.push(self.b.phi(u32_ty, &[(v, then_end), (zero, before_lbl)]));
                }
                if let Some((done_lbl, wide_end, wide_vals)) = wide {
                    let parts_end = self.b.current_label();
                    self.b.branch(done_lbl);
                    self.b.label(done_lbl);
                    self.invalidate_cache();
                    wide_vals
                        .iter()
                        .zip(&part_vals)
                        .map(|(&wv, &pv)| self.b.phi(u32_ty, &[(wv, wide_end), (pv, parts_end)]))
                        .collect()
                } else {
                    self.invalidate_cache();
                    part_vals
                }
            };
            for (k, &res) in full.iter().enumerate() {
                self.write_sgpr(dst_code.saturating_add(k as u8), res);
            }
            if let Some(ring) = self.opts.card_check
                && !card.is_empty()
            {
                self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                let scope = self.b.const_u32(SCOPE_SUBGROUP);
                let elected = self.b.emit_res(OP_GROUP_NON_UNIFORM_ELECT, bool_ty, &[scope]);
                let w3 = self.read_sgpr(rsrc_code.saturating_add(3));
                let zero = self.b.const_u32(0);
                let fields = [inst.offset as u32, zero, total_off_32, super::CARD_CHECK_SCALAR_LOAD];
                self.card_check_differ(ring, &card, &full, elected, fields, [w0, w1, num_records, w3]);
                if self.opts.card_check_takes {
                    for (k, &value) in card.iter().enumerate() {
                        self.write_sgpr(dst_code.saturating_add(k as u8), value);
                    }
                }
            }
            return Ok(());
        }

        let soff = self.read_op_u32(&soffset);
        let base_va = self.read_op_u64(&base);
        let (base_va, soff, offset) = if name.starts_with("s_load_dword") {
            let align_base = self.b.const_u64(!3);
            let align_offset = self.b.const_u32(!3);
            (
                self.b.emit_res(OP_BITWISE_AND, u64_ty, &[base_va, align_base]),
                self.b.emit_res(OP_BITWISE_AND, u32_ty, &[soff, align_offset]),
                offset & !3,
            )
        } else {
            (base_va, soff, offset)
        };
        let soff64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[soff]);
        let imm64 = match self.selected_addend {
            Some((site, value)) if site == inst.offset => self.b.emit_res(OP_U_CONVERT, u64_ty, &[value]),
            _ => self.b.const_u64(i64::from(offset) as u64),
        };
        let addr0 = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, soff64]);
        let addr_base = self.b.emit_res(OP_I_ADD, u64_ty, &[addr0, imm64]);

        if name.starts_with("s_atomic_") {
            self.lower_smem_atomic(name, dst_code, addr_base, dwords)?;
        } else if name.starts_with("s_store_") {
            let vals: Vec<u32> = (0..dwords).map(|k| self.read_sgpr(dst_code.saturating_add(k))).collect();
            self.store_words(addr_base, &vals);
        } else {
            let words = self.load_words(addr_base, usize::from(dwords), true);
            for (k, val) in words.iter().copied().enumerate() {
                let reg = dst_code.saturating_add(k as u8);
                self.write_sgpr(reg, val);
                self.vertex_sgpr_loaded_word(reg, addr_base, k);
            }
            if let Some(&slot) = self.table_cbv.desc_loads.get(&inst.offset) {
                self.store_table_cbv(slot, &words);
            }
        }
        Ok(())
    }

    pub(crate) fn decode_sbuffer_vsharp(&mut self, vkey: [u32; 3]) -> CachedSBufferVSharp {
        if let Some(&cached) = self.sbuffer_vsharp_cache.get(&vkey) {
            return cached;
        }
        let [w0, w1, num_records] = vkey;
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let aligned = self.b.const_u32(!3);
        let mask16 = self.b.const_u32(0xFFFF);
        let c16 = self.b.const_u32(16);
        let mask14 = self.b.const_u32(0x3FFF);
        let zero32 = self.b.const_u32(0);
        let base_lo = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w0, aligned]);
        let hi16 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, mask16]);
        let stride_sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[w1, c16]);
        let stride = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[stride_sh, mask14]);
        let unstrided = self.b.emit_res(OP_I_EQUAL, bool_ty, &[stride, zero32]);
        let wide_ty = self.b.ty_carry_result();
        let scaled = self.b.emit_res(OP_U_MUL_EXTENDED, wide_ty, &[num_records, stride]);
        let scaled_lo = self.b.composite_extract(u32_ty, scaled, 0);
        let scaled_hi = self.b.composite_extract(u32_ty, scaled, 1);
        let limit_lo = self.b.select(u32_ty, unstrided, num_records, scaled_lo);
        let entry = CachedSBufferVSharp {
            base_lo,
            hi16,
            unstrided,
            scaled_lo,
            scaled_hi,
            limit_lo,
        };
        self.sbuffer_vsharp_cache.insert(vkey, entry);
        entry
    }

    /// The title's first three V# words, stride included: the card bounds a scalar load by
    /// NUM_RECORDS strides as the console does.
    pub(crate) fn native_scalar_vsharp(&mut self, w0: u32, w1: u32, records: u32) -> u32 {
        let known = KnownModes { oob_select: Some(3), ..KnownModes::default() };
        let raw = self.b.const_u32(3 << 28);
        self.native_raw_vsharp([w0, w1, records, raw], false, known)
    }

    fn scalar_window_in_halves(&mut self, vsharp: CachedSBufferVSharp, soff: u32, imm: u32) -> (u32, u32, u32) {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let carry_ty = self.b.ty_carry_result();
        let zero = self.b.const_u32(0);
        let imm = self.b.const_u32(imm);
        let total = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[soff, imm]);
        let total_lo = self.b.composite_extract(u32_ty, total, 0);
        let total_hi = self.b.composite_extract(u32_ty, total, 1);
        let start = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[vsharp.base_lo, total_lo]);
        let start_lo = self.b.composite_extract(u32_ty, start, 0);
        let carry = self.b.composite_extract(u32_ty, start, 1);
        let start_hi = self.b.emit_res(OP_I_ADD, u32_ty, &[vsharp.hi16, total_hi]);
        let start_hi = self.b.emit_res(OP_I_ADD, u32_ty, &[start_hi, carry]);
        let mask16 = self.b.const_u32(0xFFFF);
        let start_hi = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[start_hi, mask16]);
        let left = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[vsharp.limit_lo, total_lo]);
        let left_lo = self.b.composite_extract(u32_ty, left, 0);
        let borrow = self.b.composite_extract(u32_ty, left, 1);
        let left_hi = self.b.emit_res(OP_I_SUB, u32_ty, &[vsharp.scaled_hi, total_hi]);
        let left_hi = self.b.emit_res(OP_I_SUB, u32_ty, &[left_hi, borrow]);
        let dword_mask = self.b.const_u32(!3);
        let left_lo = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[left_lo, dword_mask]);
        let below = self.b.emit_res(OP_I_EQUAL, bool_ty, &[left_hi, zero]);
        let left = self.b.select(u32_ty, below, left_lo, zero);
        let wide = self.b.emit_res(OP_S_GREATER_THAN, bool_ty, &[left_hi, zero]);
        let most = self.b.const_u32(0xFFFF_FFFC);
        (start_lo, start_hi, self.b.select(u32_ty, wide, most, left))
    }

    fn lower_smem_atomic(
        &mut self,
        name: &str,
        dst_code: u8,
        addr: u32,
        dwords: u8,
    ) -> Result<(), SpirvError> {
        let is_64 = name.ends_with("_x2") || dwords >= 2 && !name.contains("cmpswap");
        let scope = self.b.const_u32(SCOPE_DEVICE);
        let sem = self.b.const_u32(MEM_SEM_NONE);
        if is_64 {
            self.b.add_capability(CAP_INT64_ATOMICS);
            let u64_ty = self.b.ty_u64();
            let ptr = self.phys_ptr(addr, u64_ty, 8);
            let val = self.read_sgpr64(dst_code);
            let op = atomic_op_from_name(name);
            let res = self.b.emit_res(op, u64_ty, &[ptr, scope, sem, val]);
            self.write_sgpr64(dst_code, res);
        } else {
            let u32_ty = self.b.ty_u32();
            let ptr = self.phys_ptr(addr, u32_ty, 4);
            let val = self.read_sgpr(dst_code);
            if name.contains("cmpswap") {
                let cmp = self.read_sgpr(dst_code.saturating_add(1));
                let res = self
                    .b
                    .emit_res(OP_ATOMIC_COMPARE_EXCHANGE, u32_ty, &[ptr, scope, sem, sem, val, cmp]);
                self.write_sgpr(dst_code, res);
            } else {
                let op = atomic_op_from_name(name);
                let res = self.b.emit_res(op, u32_ty, &[ptr, scope, sem, val]);
                self.write_sgpr(dst_code, res);
            }
        }
        Ok(())
    }
}

pub(crate) fn atomic_op_from_name(name: &str) -> u32 {
    if name.contains("_swap") {
        OP_ATOMIC_EXCHANGE
    } else if name.contains("_add") {
        OP_ATOMIC_I_ADD
    } else if name.contains("_sub") {
        OP_ATOMIC_I_SUB
    } else if name.contains("_smin") || name.contains("_min_i") {
        OP_ATOMIC_S_MIN
    } else if name.contains("_umin") || name.contains("_min_u") {
        OP_ATOMIC_U_MIN
    } else if name.contains("_smax") || name.contains("_max_i") {
        OP_ATOMIC_S_MAX
    } else if name.contains("_umax") || name.contains("_max_u") {
        OP_ATOMIC_U_MAX
    } else if name.contains("_and") {
        OP_ATOMIC_AND
    } else if name.contains("_or") {
        OP_ATOMIC_OR
    } else if name.contains("_xor") {
        OP_ATOMIC_XOR
    } else {
        OP_ATOMIC_I_ADD
    }
}
