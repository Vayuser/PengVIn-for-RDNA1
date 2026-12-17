use crate::gfx10::{Instruction, Operand};

use super::image::{AddrCursor, flatten_addr_vgprs, gfx10_dim_coord_grad_counts, image_atomic_op_kind};
use super::lower::LoweringCtx;
use super::indexed_abi::*;
use super::ops::*;
use super::{ShaderStage, SpirvError};

struct DecodedImgHandle {
    valid: u32,
    srv_slot: u32,
    uav_slot: u32,
    atomic_slot: u32,
    num_class: u32,
    is_uav: u32,
    is_cube_array: u32,
}

impl<'a> LoweringCtx<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_image_indexed(
        &mut self,
        inst: &Instruction,
        name: &str,
        data: Operand,
        addr: &[Operand],
        rsrc: Operand,
        sampler: Option<Operand>,
        dmask: u8,
        dim: u8,
        r128: bool,
        a16: bool,
        d16: bool,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();
        let vec4_ty = self.b.ty_vec4_f32();
        let zero_u = self.b.const_u32(0);
        let zero_i = self.b.const_i32(0);
        let zero_f = self.b.const_f32(0.0);

        let Operand::Vector { reg: data_reg, .. } = data else {
            return Ok(());
        };

        let addr_regs = flatten_addr_vgprs(addr);
        let mut addr_words: Vec<u32> = Vec::with_capacity(addr_regs.len());
        for &r in &addr_regs {
            addr_words.push(self.read_vgpr(r));
        }

        let need_uav = name == "image_get_resinfo"
            || (name.starts_with("image_load") && !name.contains("_mip") && !((dim & 7) == 6 || (dim & 7) == 7))
            || name.starts_with("image_store");
        let need_atomic = name.starts_with("image_atomic_");
        let gather_lod = name.starts_with("image_gather4") && name.split('_').any(|t| t == "l");
        let t_count = if gather_lod {
            IMG_MIN_LOD_WORD + 1
        } else if need_atomic {
            4
        } else if need_uav {
            3
        } else {
            2
        };
        let (t_words, rsrc_is_vgpr) = self.read_desc_words(&rsrc, t_count);
        self.indexed_view_min_lod = if gather_lod { t_words.get(IMG_MIN_LOD_WORD).copied() } else { None };
        let mut t4 = [zero_u; 4];
        for (i, &w) in t_words.iter().take(4).enumerate() {
            t4[i] = w;
        }
        let is_cube = (dim & 7) == 3;
        let is_ms = (dim & 7) == 6 || (dim & 7) == 7;
        let is_sample_or_gather = name.starts_with("image_sample") || name.starts_with("image_gather4");
        let is_gather_name = name.starts_with("image_gather4");
        let tokens: Vec<_> = name
            .strip_prefix("image_sample")
            .or_else(|| name.strip_prefix("image_gather4"))
            .map(|suffix| {
                suffix
                    .split('_')
                    .filter(|token| !token.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let is_shadow_name = tokens.contains(&"c");
        let has_offset = tokens.contains(&"o");
        let has_grad = tokens.contains(&"d") || tokens.contains(&"cd");
        let need_srv = !name.starts_with("image_store") && !need_atomic;
        let is_outlined_op = name == "image_get_resinfo"
            || name.starts_with("image_load")
            || name.starts_with("image_store");
        let need_num_class = (is_gather_name && !is_shadow_name)
            || need_atomic
            || (is_outlined_op && d16);
        let need_is_uav = false;
        let need_cube_array = is_cube && (is_sample_or_gather || name == "image_get_lod");
        let img_h = if !is_outlined_op || d16 {
            self.decode_indexed_image_handle(
                t4,
                need_srv && !is_outlined_op,
                false,
                need_atomic,
                need_num_class,
                need_is_uav,
                need_cube_array,
            )
        } else {
            let c_false = self.b.const_bool(false);
            DecodedImgHandle {
                valid: c_false,
                srv_slot: zero_u,
                uav_slot: zero_u,
                atomic_slot: zero_u,
                num_class: zero_u,
                is_uav: c_false,
                is_cube_array: c_false,
            }
        };

        self.indexed_samp_lod = None;
        let (samp_slot, samp_non_uniform, texels) =
            if let Some(&lit_ssharp) = self.indexed_literal_sampler_map.get(&inst.offset) {
                let lod = sampler_lod_words_from_ssharp(lit_ssharp);
                self.indexed_samp_lod = Some([self.b.const_u32(lod[0]), self.b.const_u32(lod[1])]);
                let texels = lit_ssharp[0] & (1 << 15) != 0;
                let mut ssharp = lit_ssharp;
                if texels {
                    ssharp[0] &= !((1 << 15) | (0x7 << 9));
                    ssharp[1] = 0;
                    ssharp[2] &= !0x000F_FFFF;
                }
                (
                    self.intern_indexed_literal_sampler(ssharp, is_shadow_name),
                    false,
                    texels,
                )
            } else if let Some(s_op) = sampler {
                let (s_words, s_is_vgpr) = self.read_desc_words(&s_op, 4);
                let s0 = s_words.first().copied().unwrap_or(zero_u);
                let s1 = s_words.get(1).copied().unwrap_or(zero_u);
                let s2 = s_words.get(2).copied().unwrap_or(zero_u);
                let s3 = s_words.get(3).copied().unwrap_or(zero_u);
                self.indexed_samp_lod = Some([s2, s3]);
                (self.decode_indexed_sampler_handle(s0, s1), s_is_vgpr, false)
            } else {
                (zero_u, false, false)
            };

        let (coord_cnt, grad_cnt) = gfx10_dim_coord_grad_counts(dim);
        let _ = r128;

        if is_sample_or_gather {
            let is_gather = is_gather_name;
            let is_shadow = is_shadow_name;
            let has_bias = tokens.contains(&"b");
            let has_lod = tokens.contains(&"l");
            let is_lz = tokens.contains(&"lz");
            let has_clamp = tokens.contains(&"cl");

            let mut cursor = AddrCursor::new(&addr_words);
            let offset_packed = if has_offset {
                Some(cursor.next_u32(zero_u))
            } else {
                None
            };
            let bias_f = if has_bias {
                let u = cursor.next_u32(zero_u);
                self.b.bitcast(f32_ty, u)
            } else {
                zero_f
            };
            let dref_f = if is_shadow {
                let u = cursor.next_u32(zero_u);
                self.b.bitcast(f32_ty, u)
            } else {
                zero_f
            };
            let mut ddx_arr = [zero_f; 4];
            let mut ddy_arr = [zero_f; 4];
            if has_grad {
                // `_g16` packs the derivatives as halves even without a16.
                if a16 || tokens.contains(&"g16") {
                    let gx = self.unpack_a16_floats(&mut cursor, grad_cnt);
                    let gy = self.unpack_a16_floats(&mut cursor, grad_cnt);
                    ddx_arr[..grad_cnt].copy_from_slice(&gx[..grad_cnt]);
                    ddy_arr[..grad_cnt].copy_from_slice(&gy[..grad_cnt]);
                } else {
                    for d in &mut ddx_arr[..grad_cnt] {
                        let u = cursor.next_u32(zero_u);
                        *d = self.b.bitcast(f32_ty, u);
                    }
                    for d in &mut ddy_arr[..grad_cnt] {
                        let u = cursor.next_u32(zero_u);
                        *d = self.b.bitcast(f32_ty, u);
                    }
                }
            }
            let mut coord_arr = [zero_f; 4];
            if a16 {
                let cs = self.unpack_a16_floats(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(f32_ty, u);
                }
            }
            let lod_f = if has_lod {
                if a16 {
                    self.unpack_a16_floats(&mut cursor, 1)[0]
                } else {
                    let u = cursor.next_u32(zero_u);
                    self.b.bitcast(f32_ty, u)
                }
            } else {
                zero_f
            };
            let min_lod_f = if has_clamp {
                if a16 {
                    self.unpack_a16_floats(&mut cursor, 1)[0]
                } else {
                    let u = cursor.next_u32(zero_u);
                    self.b.bitcast(f32_ty, u)
                }
            } else {
                zero_f
            };

            let gather_comp: i32 = if is_gather {
                if dmask & 1 != 0 {
                    0
                } else if dmask & 2 != 0 {
                    1
                } else if dmask & 4 != 0 {
                    2
                } else {
                    3
                }
            } else {
                0
            };

            let is_fragment = self.opts.stage == ShaderStage::Pixel;
            let force_explicit_lz = !is_fragment && !is_gather && !has_grad && !has_lod && !is_lz;
            let lod_f = if texels { zero_f } else { lod_f };
            let has_bias = has_bias && is_fragment && !texels;
            let has_explicit_lod = has_lod || is_lz || force_explicit_lz || texels;
            let has_clamp = has_clamp && !texels;

            let res_u4 = if !is_cube && (is_shadow || !is_gather) {
                let sdim = match gfx10_dim_to_sdim(dim, false) {
                    SDIM_2DMS => SDIM_2D,
                    SDIM_2DMS_ARRAY => SDIM_2D_ARRAY,
                    other => other,
                };
                self.indexed_emit_sample_typed_val(
                    NUM_F32,
                    sdim,
                    img_h.srv_slot,
                    samp_slot,
                    rsrc_is_vgpr,
                    samp_non_uniform,
                    coord_arr,
                    ddx_arr,
                    ddy_arr,
                    offset_packed,
                    bias_f,
                    dref_f,
                    lod_f,
                    min_lod_f,
                    is_gather,
                    gather_comp,
                    is_shadow,
                    has_bias,
                    has_grad,
                    has_explicit_lod,
                    has_clamp,
                    texels,
                )
            } else {
                let zero_u4 = self.b.const_null(uvec4_ty);
                let res_var = self.b.temp_var(uvec4_ty, zero_u4);
                if is_cube {
                    let (dir3, slice_f, grad3_opt) = if texels {
                        ([coord_arr[0], coord_arr[1], coord_arr[2]], zero_f, None)
                    } else {
                        self.indexed_invert_cube_coords(
                            coord_arr[0],
                            coord_arr[1],
                            coord_arr[2],
                            has_grad
                                .then_some(([ddx_arr[0], ddx_arr[1]], [ddy_arr[0], ddy_arr[1]])),
                        )
                    };
                    let (ddx_cube, ddy_cube) = match grad3_opt {
                        Some(([x0, x1, x2], [y0, y1, y2])) => {
                            ([x0, x1, x2, zero_f], [y0, y1, y2, zero_f])
                        }
                        None if texels => (ddx_arr, ddy_arr),
                        None => ([zero_f; 4], [zero_f; 4]),
                    };
                    let arr_lbl = self.b.alloc_id();
                    let single_lbl = self.b.alloc_id();
                    let merge_lbl = self.b.alloc_id();
                    self.b.selection_merge(merge_lbl);
                    self.b.branch_cond(img_h.is_cube_array, arr_lbl, single_lbl);

                    self.b.label(arr_lbl);
                    self.invalidate_cache();
                    self.indexed_emit_sample_for_sdim(
                        SDIM_CUBE_ARRAY,
                        &img_h,
                        samp_slot,
                        rsrc_is_vgpr,
                        samp_non_uniform,
                        [dir3[0], dir3[1], dir3[2], slice_f],
                        ddx_cube,
                        ddy_cube,
                        offset_packed,
                        bias_f,
                        dref_f,
                        lod_f,
                        min_lod_f,
                        is_gather,
                        gather_comp,
                        is_shadow,
                        has_bias,
                        has_grad,
                        has_explicit_lod,
                        has_clamp,
                        texels,
                        res_var,
                    );
                    self.b.branch(merge_lbl);

                    self.b.label(single_lbl);
                    self.invalidate_cache();
                    self.indexed_emit_sample_for_sdim(
                        SDIM_CUBE,
                        &img_h,
                        samp_slot,
                        rsrc_is_vgpr,
                        samp_non_uniform,
                        [dir3[0], dir3[1], dir3[2], zero_f],
                        ddx_cube,
                        ddy_cube,
                        offset_packed,
                        bias_f,
                        dref_f,
                        lod_f,
                        min_lod_f,
                        is_gather,
                        gather_comp,
                        is_shadow,
                        has_bias,
                        has_grad,
                        has_explicit_lod,
                        has_clamp,
                        texels,
                        res_var,
                    );
                    self.b.branch(merge_lbl);

                    self.b.label(merge_lbl);
                    self.invalidate_cache();
                } else {
                    let sdim = match gfx10_dim_to_sdim(dim, false) {
                        SDIM_2DMS => SDIM_2D,
                        SDIM_2DMS_ARRAY => SDIM_2D_ARRAY,
                        other => other,
                    };
                    self.indexed_emit_sample_for_sdim(
                        sdim,
                        &img_h,
                        samp_slot,
                        rsrc_is_vgpr,
                        samp_non_uniform,
                        coord_arr,
                        ddx_arr,
                        ddy_arr,
                        offset_packed,
                        bias_f,
                        dref_f,
                        lod_f,
                        min_lod_f,
                        is_gather,
                        gather_comp,
                        is_shadow,
                        has_bias,
                        has_grad,
                        has_explicit_lod,
                        has_clamp,
                        texels,
                        res_var,
                    );
                }
                self.b.load(uvec4_ty, res_var)
            };
            let res_f4 = self.b.bitcast(vec4_ty, res_u4);
            self.write_image_result_vec4(data_reg, res_f4, dmask, d16, is_gather);
        } else if name == "image_get_resinfo" {
            self.b.add_capability(CAP_IMAGE_QUERY);
            let raw_x = addr_words.first().copied().unwrap_or(zero_u);
            let fn_id = self.get_or_emit_indexed_img_resinfo_fn(dim & 7, rsrc_is_vgpr);
            let res_v4 = self.b.func_call(uvec4_ty, fn_id, &[t4[0], t4[1], t4[2], raw_x]);
            let mut reg_i = 0u8;
            for c in 0..4u32 {
                if (dmask >> c) & 1 != 0 {
                    let u = self.b.composite_extract(u32_ty, res_v4, c);
                    self.write_vgpr(data_reg.saturating_add(reg_i), u);
                    reg_i += 1;
                }
            }
        } else if name == "image_get_lod" {
            let res_v4 = if self.opts.stage == ShaderStage::Pixel {
                self.b.add_capability(CAP_IMAGE_QUERY);
                let mut coord_arr = [zero_f; 4];
                for (i, &w) in addr_words.iter().take(4).enumerate() {
                    coord_arr[i] = self.b.bitcast(f32_ty, w);
                }
                let zero_v4 = self.b.const_null(vec4_ty);
                let res_var = self.b.temp_var(vec4_ty, zero_v4);
                if is_cube {
                    if !texels {
                        let (dir, _, _) = self.indexed_invert_cube_coords(
                            coord_arr[0],
                            coord_arr[1],
                            coord_arr[2],
                            None,
                        );
                        coord_arr = [dir[0], dir[1], dir[2], zero_f];
                    }
                    let ca_lbl = self.b.alloc_id();
                    let cu_lbl = self.b.alloc_id();
                    let cm_lbl = self.b.alloc_id();
                    self.b.selection_merge(cm_lbl);
                    self.b.branch_cond(img_h.is_cube_array, ca_lbl, cu_lbl);

                    self.b.label(ca_lbl);
                    self.invalidate_cache();
                    self.indexed_emit_query_lod(
                        SDIM_CUBE_ARRAY,
                        &img_h,
                        samp_slot,
                        rsrc_is_vgpr,
                        samp_non_uniform,
                        coord_arr,
                        texels,
                        res_var,
                    );
                    self.b.branch(cm_lbl);

                    self.b.label(cu_lbl);
                    self.invalidate_cache();
                    self.indexed_emit_query_lod(
                        SDIM_CUBE,
                        &img_h,
                        samp_slot,
                        rsrc_is_vgpr,
                        samp_non_uniform,
                        coord_arr,
                        texels,
                        res_var,
                    );
                    self.b.branch(cm_lbl);

                    self.b.label(cm_lbl);
                    self.invalidate_cache();
                } else {
                    let sdim = match gfx10_dim_to_sdim(dim, false) {
                        SDIM_2DMS => SDIM_2D,
                        SDIM_2DMS_ARRAY => SDIM_2D_ARRAY,
                        other => other,
                    };
                    self.indexed_emit_query_lod(
                        sdim,
                        &img_h,
                        samp_slot,
                        rsrc_is_vgpr,
                        samp_non_uniform,
                        coord_arr,
                        texels,
                        res_var,
                    );
                }
                self.b.load(vec4_ty, res_var)
            } else {
                self.b.const_null(vec4_ty)
            };
            self.write_image_result_vec4(data_reg, res_v4, dmask, d16, false);
        } else if name.starts_with("image_load") {
            let has_mip = name.contains("_mip");
            let mut cursor = AddrCursor::new(&addr_words);
            let mut coord_arr = [zero_i; 4];
            if a16 {
                let cs = self.unpack_a16_ints(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(i32_ty, u);
                }
            }
            let lod_or_sample = if has_mip {
                if a16 {
                    self.unpack_a16_ints(&mut cursor, 1)[0]
                } else {
                    let u = cursor.next_u32(zero_u);
                    self.b.bitcast(i32_ty, u)
                }
            } else if is_ms {
                coord_arr[coord_cnt.saturating_sub(1)]
            } else {
                zero_i
            };

            let ivec4_ty = self.b.ty_ivec4();
            let coord4 = self.b.composite_construct(ivec4_ty, &coord_arr);
            let fn_id = self.get_or_emit_indexed_img_load_fn(dim & 7, has_mip, is_ms, rsrc_is_vgpr);
            let res_u4 = self
                .b
                .func_call(uvec4_ty, fn_id, &[t4[0], t4[1], t4[2], coord4, lod_or_sample]);
            let res_f4 = self.b.bitcast(vec4_ty, res_u4);
            let d16_ints = d16.then(|| {
                let c0 = self.b.const_u32(0);
                let c2 = self.b.const_u32(2);
                let is_int = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[img_h.num_class, c0]);
                let is_sint = self.b.emit_res(OP_I_EQUAL, bool_ty, &[img_h.num_class, c2]);
                (is_int, is_sint)
            });
            self.write_image_result_with_ints(data_reg, res_f4, dmask, d16, false, d16_ints);
        } else if name.starts_with("image_store") {
            let mut cursor = AddrCursor::new(&addr_words);
            let mut coord_arr = [zero_i; 4];
            if a16 {
                let cs = self.unpack_a16_ints(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(i32_ty, u);
                }
            }
            let sample = if is_ms {
                coord_arr[coord_cnt.saturating_sub(1)]
            } else {
                zero_i
            };
            let d16_ints = d16.then(|| {
                let c0 = self.b.const_u32(0);
                let c2 = self.b.const_u32(2);
                let is_int = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[img_h.num_class, c0]);
                let is_sint = self.b.emit_res(OP_I_EQUAL, bool_ty, &[img_h.num_class, c2]);
                (is_int, is_sint)
            });
            let data_f4 = self.read_image_store_vec4_with_ints(data_reg, dmask, d16_ints);
            let udim = gfx10_dim_to_udim(dim);
            let active = self.exec_active();
            let ivec4_ty = self.b.ty_ivec4();
            let void_ty = self.b.ty_void();
            let coord4 = self.b.composite_construct(ivec4_ty, &coord_arr);
            let fn_id = self.get_or_emit_indexed_img_store_fn(udim, is_ms, rsrc_is_vgpr);
            self.b
                .func_call(void_ty, fn_id, &[active, t4[0], t4[2], coord4, sample, data_f4]);
        } else if name.starts_with("image_atomic_") {
            let mut cursor = AddrCursor::new(&addr_words);
            let mut coord_arr = [zero_i; 4];
            if a16 {
                let cs = self.unpack_a16_ints(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(i32_ty, u);
                }
            }
            let sample = if is_ms {
                self.b.bitcast(u32_ty, coord_arr[coord_cnt.saturating_sub(1)])
            } else {
                zero_u
            };
            let op_kind = image_atomic_op_kind(name).unwrap_or(RAW_DESC_ATOMIC_ADD);
            let is_cmpswap = op_kind == RAW_DESC_ATOMIC_CMPSWAP;
            let (data0, data1) = if is_cmpswap {
                (
                    self.read_vgpr(data_reg.saturating_add(1)),
                    self.read_vgpr(data_reg),
                )
            } else {
                (self.read_vgpr(data_reg), zero_u)
            };
            let udim = gfx10_dim_to_udim(dim);
            let non_null = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[img_h.atomic_slot, zero_u]);
            let res_var = self.b.temp_var(u32_ty, zero_u);

            self.emit_guarded(|ctx| {
                let do_lbl = ctx.b.alloc_id();
                let done_lbl = ctx.b.alloc_id();
                ctx.b.selection_merge(done_lbl);
                ctx.b.branch_cond(non_null, do_lbl, done_lbl);

                ctx.b.label(do_lbl);
                ctx.invalidate_cache();
                ctx.indexed_emit_uav_atomic(
                    udim,
                    &img_h,
                    rsrc_is_vgpr,
                    coord_arr,
                    sample,
                    op_kind,
                    data0,
                    data1,
                    res_var,
                );
                ctx.b.branch(done_lbl);

                ctx.b.label(done_lbl);
                ctx.invalidate_cache();
            });

            let glc = (inst.words.first().copied().unwrap_or(0) >> 13) & 1 != 0;
            if glc {
                let r = self.b.load(u32_ty, res_var);
                self.write_vgpr(data_reg, r);
            }
        } else {
            return Err(SpirvError::UnsupportedOpcode {
                offset: inst.offset,
                opcode: name.to_string(),
            });
        }

        Ok(())
    }

    fn get_or_emit_indexed_img_resinfo_fn(&mut self, dim_kind: u8, non_uniform: bool) -> u32 {
        let key = (dim_kind, non_uniform);
        if let Some(&fn_id) = self.indexed_img_resinfo_fns.get(&key) {
            return fn_id;
        }
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();

        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function(
            "indexed image resinfo",
            uvec4_ty,
            &[u32_ty, u32_ty, u32_ty, u32_ty],
            FUNC_CONTROL_NONE,
        );

        let zero_u = self.b.const_u32(0);
        let is_cube = dim_kind == 3;
        let img_h = self.decode_indexed_image_handle(
            [p[0], p[1], p[2], zero_u],
            true,
            true,
            false,
            true,
            true,
            is_cube,
        );
        let raw_x = p[3];
        let one_f_bits = self.b.const_u32(0x3F80_0000);
        let is_fl = self
            .b
            .emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[raw_x, one_f_bits]);
        let fl_x = self.b.bitcast(f32_ty, raw_x);
        let fl_u = self.b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[fl_x]);
        let lod_u = self.b.select(u32_ty, is_fl, fl_u, raw_x);

        let zero_u4 = self.b.const_null(uvec4_ty);
        let res_var = self.b.temp_var(uvec4_ty, zero_u4);
        let valid_lbl = self.b.alloc_id();
        let done_lbl = self.b.alloc_id();
        self.b.selection_merge(done_lbl);
        self.b.branch_cond(img_h.valid, valid_lbl, done_lbl);

        self.b.label(valid_lbl);
        self.invalidate_cache();

        let uav_lbl = self.b.alloc_id();
        let srv_lbl = self.b.alloc_id();
        let inner_merge = self.b.alloc_id();
        self.b.selection_merge(inner_merge);
        self.b.branch_cond(img_h.is_uav, uav_lbl, srv_lbl);

        self.b.label(uav_lbl);
        self.invalidate_cache();
        let udim = gfx10_dim_to_udim(dim_kind);
        self.indexed_emit_uav_resinfo(udim, &img_h, non_uniform, res_var);
        self.b.branch(inner_merge);

        self.b.label(srv_lbl);
        self.invalidate_cache();
        if is_cube {
            let ca_lbl = self.b.alloc_id();
            let cu_lbl = self.b.alloc_id();
            let cm_lbl = self.b.alloc_id();
            self.b.selection_merge(cm_lbl);
            self.b.branch_cond(img_h.is_cube_array, ca_lbl, cu_lbl);

            self.b.label(ca_lbl);
            self.invalidate_cache();
            self.indexed_emit_srv_resinfo(SDIM_CUBE_ARRAY, &img_h, lod_u, non_uniform, res_var);
            self.b.branch(cm_lbl);

            self.b.label(cu_lbl);
            self.invalidate_cache();
            self.indexed_emit_srv_resinfo(SDIM_CUBE, &img_h, lod_u, non_uniform, res_var);
            self.b.branch(cm_lbl);

            self.b.label(cm_lbl);
            self.invalidate_cache();
        } else {
            let sdim = gfx10_dim_to_sdim(dim_kind, false);
            self.indexed_emit_srv_resinfo(sdim, &img_h, lod_u, non_uniform, res_var);
        }
        self.b.branch(inner_merge);

        self.b.label(inner_merge);
        self.invalidate_cache();
        self.b.branch(done_lbl);

        self.b.label(done_lbl);
        self.invalidate_cache();

        let res_v4 = self.b.load(uvec4_ty, res_var);
        self.b.ret_val(res_v4);
        let fn_id = self.b.end_helper_function(state);
        let suffix = if non_uniform { "_nu" } else { "" };
        self.b.name(fn_id, &format!("indexed_img_resinfo_d{dim_kind}{suffix}"));
        self.invalidate_cache();
        self.cache = saved_cache;
        self.indexed_img_resinfo_fns.insert(key, fn_id);
        fn_id
    }

    fn get_or_emit_indexed_img_load_fn(
        &mut self,
        dim_kind: u8,
        has_mip: bool,
        is_ms: bool,
        non_uniform: bool,
    ) -> u32 {
        let key = (dim_kind, has_mip, is_ms, non_uniform);
        if let Some(&fn_id) = self.indexed_img_load_fns.get(&key) {
            return fn_id;
        }
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let ivec4_ty = self.b.ty_ivec4();
        let uvec4_ty = self.b.ty_uvec4();

        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function(
            "indexed image load",
            uvec4_ty,
            &[u32_ty, u32_ty, u32_ty, ivec4_ty, i32_ty],
            FUNC_CONTROL_NONE,
        );

        let zero_u = self.b.const_u32(0);
        let zero_i = self.b.const_i32(0);
        let need_uav = !has_mip && !is_ms;
        let img_h = self.decode_indexed_image_handle(
            [p[0], p[1], p[2], zero_u],
            true,
            need_uav,
            false,
            true,
            need_uav,
            false,
        );
        let fetch_sdim = match dim_kind {
            3 => SDIM_2D_ARRAY,
            _ => gfx10_dim_to_sdim(dim_kind, false),
        };
        let udim = gfx10_dim_to_udim(dim_kind);
        let max_coord_n = sdim_fetch_coord_count(fetch_sdim).max(if need_uav {
            udim_coord_count(udim)
        } else {
            0
        });
        let mut coord_arr = [zero_i; 4];
        for (i, slot) in coord_arr.iter_mut().take(max_coord_n).enumerate() {
            *slot = self.b.composite_extract(i32_ty, p[3], i as u32);
        }
        let lod_or_sample = p[4];

        let zero_u4 = self.b.const_null(uvec4_ty);
        let res_var = self.b.temp_var(uvec4_ty, zero_u4);

        if has_mip || is_ms {
            self.indexed_emit_fetch_dispatch(
                fetch_sdim,
                &img_h,
                non_uniform,
                coord_arr,
                lod_or_sample,
                is_ms,
                res_var,
            );
        } else {
            let uav_lbl = self.b.alloc_id();
            let srv_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(img_h.is_uav, uav_lbl, srv_lbl);

            self.b.label(uav_lbl);
            self.invalidate_cache();
            self.indexed_emit_uav_read_dispatch(
                udim,
                &img_h,
                non_uniform,
                coord_arr,
                zero_i,
                false,
                res_var,
            );
            self.b.branch(merge_lbl);

            self.b.label(srv_lbl);
            self.invalidate_cache();
            self.indexed_emit_fetch_dispatch(
                fetch_sdim,
                &img_h,
                non_uniform,
                coord_arr,
                zero_i,
                false,
                res_var,
            );
            self.b.branch(merge_lbl);

            self.b.label(merge_lbl);
            self.invalidate_cache();
        }

        let res_u4 = self.b.load(uvec4_ty, res_var);
        self.b.ret_val(res_u4);
        let fn_id = self.b.end_helper_function(state);
        self.b.name(
            fn_id,
            &format!(
                "indexed_img_load_d{dim_kind}{}{}{}",
                if has_mip { "_m" } else { "" },
                if is_ms { "_ms" } else { "" },
                if non_uniform { "_nu" } else { "" },
            ),
        );
        self.invalidate_cache();
        self.cache = saved_cache;
        self.indexed_img_load_fns.insert(key, fn_id);
        fn_id
    }

    fn get_or_emit_indexed_img_store_fn(&mut self, udim: u32, is_ms: bool, non_uniform: bool) -> u32 {
        let key = (udim, is_ms, non_uniform);
        if let Some(&fn_id) = self.indexed_img_store_fns.get(&key) {
            return fn_id;
        }
        let void_ty = self.b.ty_void();
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let ivec4_ty = self.b.ty_ivec4();
        let vec4_ty = self.b.ty_vec4_f32();

        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function(
            "indexed image store",
            void_ty,
            &[bool_ty, u32_ty, u32_ty, ivec4_ty, i32_ty, vec4_ty],
            FUNC_CONTROL_NONE,
        );

        let zero_u = self.b.const_u32(0);
        let zero_i = self.b.const_i32(0);
        let img_h = self.decode_indexed_image_handle(
            [p[1], zero_u, p[2], zero_u],
            false,
            true,
            false,
            true,
            false,
            false,
        );
        let coord_n = udim_coord_count(udim);
        let mut coord_arr = [zero_i; 4];
        for (i, slot) in coord_arr.iter_mut().take(coord_n).enumerate() {
            *slot = self.b.composite_extract(i32_ty, p[3], i as u32);
        }

        let non_null = self
            .b
            .emit_res(OP_I_NOT_EQUAL, bool_ty, &[img_h.uav_slot, zero_u]);
        let do_write = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[p[0], non_null]);
        let write_lbl = self.b.alloc_id();
        let done_lbl = self.b.alloc_id();
        self.b.selection_merge(done_lbl);
        self.b.branch_cond(do_write, write_lbl, done_lbl);

        self.b.label(write_lbl);
        self.invalidate_cache();
        self.indexed_emit_uav_write_dispatch(
            udim,
            &img_h,
            non_uniform,
            coord_arr,
            p[4],
            is_ms,
            p[5],
        );
        self.b.branch(done_lbl);

        self.b.label(done_lbl);
        self.invalidate_cache();
        self.b.ret();

        let fn_id = self.b.end_helper_function(state);
        self.b.name(
            fn_id,
            &format!(
                "indexed_img_store_u{udim}{}{}",
                if is_ms { "_ms" } else { "" },
                if non_uniform { "_nu" } else { "" },
            ),
        );
        self.invalidate_cache();
        self.cache = saved_cache;
        self.indexed_img_store_fns.insert(key, fn_id);
        fn_id
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_indexed_image_handle(
        &mut self,
        t4: [u32; 4],
        need_srv: bool,
        need_uav: bool,
        need_atomic: bool,
        need_num_class: bool,
        need_is_uav: bool,
        need_cube_array: bool,
    ) -> DecodedImgHandle {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let c_false = self.b.const_bool(false);
        let c16 = self.b.const_u32(16);
        let magic = self.b.const_u32(IMG_MAGIC_HI);
        let hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[t4[0], c16]);
        let valid = self.b.emit_res(OP_I_EQUAL, bool_ty, &[hi, magic]);

        let srv_slot = if need_srv {
            self.b.select(u32_ty, valid, t4[1], zero)
        } else {
            zero
        };
        let uav_slot = if need_uav {
            let max_uav = self.b.const_u32(MAX_STORAGE_IMAGES - 1);
            let uav_clamped = self.b.glsl(u32_ty, GLSL_U_MIN, &[t4[2], max_uav]);
            self.b.select(u32_ty, valid, uav_clamped, zero)
        } else {
            zero
        };
        let atomic_slot = if need_atomic {
            let max_uav = self.b.const_u32(MAX_STORAGE_IMAGES - 1);
            let atm_clamped = self.b.glsl(u32_ty, GLSL_U_MIN, &[t4[3], max_uav]);
            self.b.select(u32_ty, valid, atm_clamped, zero)
        } else {
            zero
        };

        let num_class = if need_num_class {
            let c4 = self.b.const_u32(4);
            let c3 = self.b.const_u32(3);
            let nc_raw = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[t4[0], c4]);
            let nc_masked = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[nc_raw, c3]);
            self.b.select(u32_ty, valid, nc_masked, zero)
        } else {
            zero
        };

        let is_uav = if need_is_uav {
            let uav_bit = self.b.const_u32(IMG_FLAG_IS_UAV);
            let uav_and = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[t4[0], uav_bit]);
            let uav_nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[uav_and, zero]);
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[valid, uav_nz])
        } else {
            c_false
        };

        let is_cube_array = if need_cube_array {
            let ca_bit = self.b.const_u32(IMG_FLAG_IS_CUBE_ARRAY);
            let ca_and = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[t4[0], ca_bit]);
            let ca_nz = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[ca_and, zero]);
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[valid, ca_nz])
        } else {
            c_false
        };

        DecodedImgHandle {
            valid,
            srv_slot,
            uav_slot,
            atomic_slot,
            num_class,
            is_uav,
            is_cube_array,
        }
    }

    fn decode_indexed_sampler_handle(&mut self, s0: u32, s1: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let magic = self.b.const_u32(SAMP_MAGIC);
        let valid = self.b.emit_res(OP_I_EQUAL, bool_ty, &[s0, magic]);
        let max_s = self.b.const_u32(MAX_SAMPLERS - 1);
        let clamped = self.b.glsl(u32_ty, GLSL_U_MIN, &[s1, max_s]);
        self.b.select(u32_ty, valid, clamped, zero)
    }

    fn intern_indexed_literal_sampler(&mut self, ssharp: [u32; 4], compare: bool) -> u32 {
        for &(existing, compared, spec_id) in &self.indexed_literal_samplers {
            if existing == ssharp && compared == compare {
                return spec_id;
            }
        }
        let spec_idx = self.indexed_literal_samplers.len() as u32;
        let id = self.b.spec_const_u32(spec_idx, 0);
        self.indexed_literal_samplers.push((ssharp, compare, id));
        id
    }

    fn indexed_load_sampled_image(
        &mut self,
        num_class: u32,
        sdim: u32,
        slot: u32,
        non_uniform: bool,
    ) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let max_srv = self.b.const_u32(sampled_binding_capacity(num_class, sdim) - 1);
        let slot = self.b.glsl(u32_ty, GLSL_U_MIN, &[slot, max_srv]);
        let (arr_var, img_ty) = self.b.indexed_sampled_image_array_var(num_class, sdim);
        let idx = if non_uniform {
            self.b.add_capability(CAP_SHADER_NON_UNIFORM);
            self.b.add_capability(CAP_SAMPLED_IMAGE_ARRAY_NON_UNIFORM_INDEXING);
            let c = self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[slot]);
            self.b.decorate(c, DEC_NON_UNIFORM, &[]);
            c
        } else {
            slot
        };
        let ptr_ty = self.b.ty_ptr(SC_UNIFORM_CONSTANT, img_ty);
        let ptr = self.b.access_chain(ptr_ty, arr_var, &[idx]);
        if non_uniform {
            self.b.decorate(ptr, DEC_NON_UNIFORM, &[]);
        }
        let img = self.b.load(img_ty, ptr);
        if non_uniform {
            self.b.decorate(img, DEC_NON_UNIFORM, &[]);
        }
        (img, img_ty)
    }

    fn indexed_load_sampler(&mut self, slot: u32, non_uniform: bool) -> u32 {
        let u32_ty = self.b.ty_u32();
        let arr_var = self.b.indexed_sampler_array_var();
        let samp_ty = self.b.ty_sampler();
        let idx = if non_uniform {
            self.b.add_capability(CAP_SHADER_NON_UNIFORM);
            self.b.add_capability(CAP_SAMPLED_IMAGE_ARRAY_NON_UNIFORM_INDEXING);
            let c = self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[slot]);
            self.b.decorate(c, DEC_NON_UNIFORM, &[]);
            c
        } else {
            slot
        };
        let ptr_ty = self.b.ty_ptr(SC_UNIFORM_CONSTANT, samp_ty);
        let ptr = self.b.access_chain(ptr_ty, arr_var, &[idx]);
        if non_uniform {
            self.b.decorate(ptr, DEC_NON_UNIFORM, &[]);
        }
        let samp = self.b.load(samp_ty, ptr);
        if non_uniform {
            self.b.decorate(samp, DEC_NON_UNIFORM, &[]);
        }
        samp
    }

    fn indexed_make_sampled_image(
        &mut self,
        img: u32,
        img_ty: u32,
        samp: u32,
        non_uniform: bool,
    ) -> u32 {
        let si_ty = self.b.ty_sampled_image(img_ty);
        let si = self.b.emit_res(OP_SAMPLED_IMAGE, si_ty, &[img, samp]);
        if non_uniform {
            self.b.decorate(si, DEC_NON_UNIFORM, &[]);
        }
        si
    }

    fn indexed_storage_image_ptr(
        &mut self,
        ufam: u32,
        udim: u32,
        slot: u32,
        non_uniform: bool,
    ) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let (arr_var, img_ty) = self.b.indexed_storage_image_array_var(ufam, udim);
        let idx = if non_uniform {
            self.b.add_capability(CAP_SHADER_NON_UNIFORM);
            self.b.add_capability(CAP_STORAGE_IMAGE_ARRAY_NON_UNIFORM_INDEXING);
            let c = self.b.emit_res(OP_COPY_OBJECT, u32_ty, &[slot]);
            self.b.decorate(c, DEC_NON_UNIFORM, &[]);
            c
        } else {
            slot
        };
        let ptr_ty = self.b.ty_ptr(SC_UNIFORM_CONSTANT, img_ty);
        let ptr = self.b.access_chain(ptr_ty, arr_var, &[idx]);
        if non_uniform {
            self.b.decorate(ptr, DEC_NON_UNIFORM, &[]);
        }
        (ptr, img_ty)
    }

    fn indexed_load_storage_image(
        &mut self,
        ufam: u32,
        udim: u32,
        slot: u32,
        non_uniform: bool,
    ) -> u32 {
        let (ptr, img_ty) = self.indexed_storage_image_ptr(ufam, udim, slot, non_uniform);
        let img = self.b.load(img_ty, ptr);
        if non_uniform {
            self.b.decorate(img, DEC_NON_UNIFORM, &[]);
        }
        img
    }

    #[allow(clippy::type_complexity)]
    fn indexed_invert_cube_coords(
        &mut self,
        u: u32,
        v: u32,
        z: u32,
        grads: Option<([u32; 2], [u32; 2])>,
    ) -> ([u32; 3], u32, Option<([u32; 3], [u32; 3])>) {
        let f32_ty = self.b.ty_f32();
        let i32_ty = self.b.ty_i32();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();

        let f_1_5 = self.b.const_f32(1.5);
        let f_2 = self.b.const_f32(2.0);
        let f_1 = self.b.const_f32(1.0);
        let f_n1 = self.b.const_f32(-1.0);
        let f_0 = self.b.const_f32(0.0);

        let du = self.b.emit_res(OP_F_SUB, f32_ty, &[u, f_1_5]);
        let dv = self.b.emit_res(OP_F_SUB, f32_ty, &[v, f_1_5]);
        let s = self.b.emit_res(OP_F_MUL, f32_ty, &[du, f_2]);
        let t = self.b.emit_res(OP_F_MUL, f32_ty, &[dv, f_2]);
        let ns = self.b.emit_res(OP_F_NEGATE, f32_ty, &[s]);
        let nt = self.b.emit_res(OP_F_NEGATE, f32_ty, &[t]);

        let z_floor = self.b.glsl(f32_ty, GLSL_FLOOR, &[z]);
        let z_i = self.b.emit_res(OP_CONVERT_F_TO_S, i32_ty, &[z_floor]);
        let z_u = self.b.bitcast(u32_ty, z_i);
        let c7 = self.b.const_u32(7);
        let c3 = self.b.const_u32(3);
        let face = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[z_u, c7]);
        let slice_u = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[z_u, c3]);
        let slice_f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[slice_u]);

        let select_face = |ctx: &mut Self, v0: u32, v1: u32, v2: u32, v3: u32, v4: u32, v5: u32| {
            let eq = |ctx: &mut Self, k: u32| {
                let ck = ctx.b.const_u32(k);
                ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[face, ck])
            };
            let is0 = eq(ctx, 0);
            let is1 = eq(ctx, 1);
            let is2 = eq(ctx, 2);
            let is3 = eq(ctx, 3);
            let is4 = eq(ctx, 4);
            let r = ctx.b.select(f32_ty, is4, v4, v5);
            let r = ctx.b.select(f32_ty, is3, v3, r);
            let r = ctx.b.select(f32_ty, is2, v2, r);
            let r = ctx.b.select(f32_ty, is1, v1, r);
            ctx.b.select(f32_ty, is0, v0, r)
        };

        let dx = select_face(self, f_1, f_n1, s, s, s, ns);
        let dy = select_face(self, nt, nt, f_1, f_n1, nt, nt);
        let dz = select_face(self, ns, s, t, nt, f_1, f_n1);

        let grad3 = grads.map(|(ddx2, ddy2)| {
            let map_g = |ctx: &mut Self, g: [u32; 2]| {
                let gs = ctx.b.emit_res(OP_F_MUL, f32_ty, &[g[0], f_2]);
                let gt = ctx.b.emit_res(OP_F_MUL, f32_ty, &[g[1], f_2]);
                let ngs = ctx.b.emit_res(OP_F_NEGATE, f32_ty, &[gs]);
                let ngt = ctx.b.emit_res(OP_F_NEGATE, f32_ty, &[gt]);
                let gx = select_face(ctx, f_0, f_0, gs, gs, gs, ngs);
                let gy = select_face(ctx, ngt, ngt, f_0, f_0, ngt, ngt);
                let gz = select_face(ctx, ngs, gs, gt, ngt, f_0, f_0);
                [gx, gy, gz]
            };
            let gx = map_g(self, ddx2);
            let gy = map_g(self, ddy2);
            (gx, gy)
        });

        ([dx, dy, dz], slice_f, grad3)
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_sample_for_sdim(
        &mut self,
        sdim: u32,
        img_h: &DecodedImgHandle,
        samp_slot: u32,
        rsrc_non_uniform: bool,
        samp_non_uniform: bool,
        coord_arr: [u32; 4],
        ddx_arr: [u32; 4],
        ddy_arr: [u32; 4],
        offset_packed: Option<u32>,
        bias_f: u32,
        dref_f: u32,
        lod_f: u32,
        min_lod_f: u32,
        is_gather: bool,
        gather_comp: i32,
        is_shadow: bool,
        has_bias: bool,
        has_grad: bool,
        has_explicit_lod: bool,
        has_min_lod: bool,
        texels: bool,
        res_var: u32,
    ) {
        if is_shadow || !is_gather {
            self.indexed_emit_sample_typed(
                NUM_F32,
                sdim,
                img_h.srv_slot,
                samp_slot,
                rsrc_non_uniform,
                samp_non_uniform,
                coord_arr,
                ddx_arr,
                ddy_arr,
                offset_packed,
                bias_f,
                dref_f,
                lod_f,
                min_lod_f,
                is_gather,
                gather_comp,
                is_shadow,
                has_bias,
                has_grad,
                has_explicit_lod,
                has_min_lod,
                texels,
                res_var,
            );
            return;
        }

        let lbl_f32 = self.b.alloc_id();
        let lbl_u32 = self.b.alloc_id();
        let lbl_i32 = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.switch(
            img_h.num_class,
            lbl_f32,
            &[(NUM_U32, lbl_u32), (NUM_I32, lbl_i32)],
        );

        for (lbl, nc) in [
            (lbl_f32, NUM_F32),
            (lbl_u32, NUM_U32),
            (lbl_i32, NUM_I32),
        ] {
            self.b.label(lbl);
            self.invalidate_cache();
            self.indexed_emit_sample_typed(
                nc,
                sdim,
                img_h.srv_slot,
                samp_slot,
                rsrc_non_uniform,
                samp_non_uniform,
                coord_arr,
                ddx_arr,
                ddy_arr,
                offset_packed,
                bias_f,
                dref_f,
                lod_f,
                min_lod_f,
                is_gather,
                gather_comp,
                false,
                has_bias,
                has_grad,
                has_explicit_lod,
                has_min_lod,
                texels,
                res_var,
            );
            self.b.branch(merge);
        }

        self.b.label(merge);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_sample_typed(
        &mut self,
        num_class: u32,
        sdim: u32,
        srv_slot: u32,
        samp_slot: u32,
        rsrc_non_uniform: bool,
        samp_non_uniform: bool,
        coord_arr: [u32; 4],
        ddx_arr: [u32; 4],
        ddy_arr: [u32; 4],
        offset_packed: Option<u32>,
        bias_f: u32,
        dref_f: u32,
        lod_f: u32,
        min_lod_f: u32,
        is_gather: bool,
        gather_comp: i32,
        is_shadow: bool,
        has_bias: bool,
        has_grad: bool,
        has_explicit_lod: bool,
        has_min_lod: bool,
        texels: bool,
        res_var: u32,
    ) {
        let raw_res_u4 = self.indexed_emit_sample_typed_val(
            num_class,
            sdim,
            srv_slot,
            samp_slot,
            rsrc_non_uniform,
            samp_non_uniform,
            coord_arr,
            ddx_arr,
            ddy_arr,
            offset_packed,
            bias_f,
            dref_f,
            lod_f,
            min_lod_f,
            is_gather,
            gather_comp,
            is_shadow,
            has_bias,
            has_grad,
            has_explicit_lod,
            has_min_lod,
            texels,
        );
        self.b.store(res_var, raw_res_u4);
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_sample_typed_val(
        &mut self,
        num_class: u32,
        sdim: u32,
        srv_slot: u32,
        samp_slot: u32,
        rsrc_non_uniform: bool,
        samp_non_uniform: bool,
        mut coord_arr: [u32; 4],
        mut ddx_arr: [u32; 4],
        mut ddy_arr: [u32; 4],
        offset_packed: Option<u32>,
        bias_f: u32,
        dref_f: u32,
        lod_f: u32,
        min_lod_f: u32,
        is_gather: bool,
        gather_comp: i32,
        is_shadow: bool,
        has_bias: bool,
        has_grad: bool,
        has_explicit_lod: bool,
        has_min_lod: bool,
        texels: bool,
    ) -> u32 {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let uvec4_ty = self.b.ty_uvec4();
        let vec4_ty = self.b.ty_vec4_f32();
        let (img, img_ty) =
            self.indexed_load_sampled_image(num_class, sdim, srv_slot, rsrc_non_uniform);

        let spatial = sdim_spatial_count(sdim);
        let coord_n = sdim_sample_coord_count(sdim);
        let is_cube = matches!(sdim, SDIM_CUBE | SDIM_CUBE_ARRAY);
        let supports_offset = !is_cube;
        let texel_size = texels.then(|| {
            self.indexed_normalize_texels(
                img,
                sdim,
                &mut coord_arr,
                has_grad.then_some((&mut ddx_arr, &mut ddy_arr)),
                offset_packed,
            )
        });
        let samp = self.indexed_load_sampler(samp_slot, samp_non_uniform);
        let si = self.indexed_make_sampled_image(
            img,
            img_ty,
            samp,
            rsrc_non_uniform || samp_non_uniform,
        );

        let mut const_off_id: Option<u32> = None;
        let mut dyn_off_id: Option<u32> = None;
        if supports_offset && let Some(off_w) = offset_packed {
            if let Some(packed_const) = self.b.const_u32_val(off_w) {
                const_off_id = Some(self.indexed_const_offset_ivec(packed_const, spatial));
            } else if is_gather {
                self.b.add_capability(CAP_IMAGE_GATHER_EXTENDED);
                dyn_off_id = Some(self.indexed_dyn_offset_ivec(off_w, spatial));
            } else {
                self.b.add_capability(CAP_IMAGE_QUERY);
                let c0 = self.b.const_u32(0);
                let sz_n = sdim_query_size_count(sdim);
                let sz_ty = self.indexed_uvec_ty(sz_n);
                let sz = texel_size.unwrap_or_else(|| {
                    self.b.emit_res(OP_IMAGE_QUERY_SIZE_LOD, sz_ty, &[img, c0])
                });
                let f1 = self.b.const_f32(1.0);
                for (i, shift) in [0u32, 8, 16].into_iter().take(spatial).enumerate() {
                    let sh_c = self.b.const_u32(shift);
                    let w6 = self.b.const_u32(6);
                    let off_u = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[off_w, sh_c, w6]);
                    let off_i = self.b.bitcast(i32_ty, off_u);
                    let off_f = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[off_i]);
                    let dim_u = if sz_n == 1 {
                        sz
                    } else {
                        self.b.composite_extract(u32_ty, sz, i as u32)
                    };
                    let dim_f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[dim_u]);
                    let dim_safe = self.b.glsl(f32_ty, GLSL_F_MAX, &[dim_f, f1]);
                    let delta = self.b.emit_res(OP_F_DIV, f32_ty, &[off_f, dim_safe]);
                    coord_arr[i] = self.b.emit_res(OP_F_ADD, f32_ty, &[coord_arr[i], delta]);
                }
            }
        }

        let coord_v = self.indexed_pack_fvec(&coord_arr[..coord_n]);

        let ret_elem_ty = match num_class {
            NUM_U32 => u32_ty,
            NUM_I32 => i32_ty,
            _ => f32_ty,
        };
        let ret_vec4_ty = self.b.ty_vec(ret_elem_ty, 4);

        let gather_lod = is_gather
            && has_explicit_lod
            && !has_grad
            && matches!(sdim, SDIM_2D | SDIM_2D_ARRAY)
            && lod_f != self.b.const_f32(0.0);
        if gather_lod {
            self.indexed_gather_at_level(img, si, sdim, &coord_arr, lod_f, offset_packed, gather_comp, is_shadow, dref_f, ret_elem_ty)
        } else if is_gather {
            let mut op_mask = IMG_OP_NONE;
            let mut op_args: Vec<u32> = Vec::new();
            if let Some(co) = const_off_id {
                op_mask |= IMG_OP_CONST_OFFSET;
                op_args.push(co);
            } else if let Some(doff) = dyn_off_id {
                op_mask |= IMG_OP_OFFSET;
                op_args.push(doff);
            }
            if is_shadow {
                let mut ops = vec![si, coord_v, dref_f];
                if op_mask != IMG_OP_NONE {
                    ops.push(op_mask);
                    ops.extend_from_slice(&op_args);
                }
                let r = self.b.emit_res(OP_IMAGE_DREF_GATHER, vec4_ty, &ops);
                self.b.bitcast(uvec4_ty, r)
            } else {
                let comp_i = self.b.const_i32(gather_comp);
                let mut ops = vec![si, coord_v, comp_i];
                if op_mask != IMG_OP_NONE {
                    ops.push(op_mask);
                    ops.extend_from_slice(&op_args);
                }
                let r = self.b.emit_res(OP_IMAGE_GATHER, ret_vec4_ty, &ops);
                if ret_vec4_ty == uvec4_ty {
                    r
                } else {
                    self.b.bitcast(uvec4_ty, r)
                }
            }
        } else {
            let explicit = has_grad || has_explicit_lod;
            let mut op_mask = IMG_OP_NONE;
            let mut op_args: Vec<u32> = Vec::new();

            if !explicit && has_bias {
                op_mask |= IMG_OP_BIAS;
                op_args.push(bias_f);
            }
            if explicit && !has_grad {
                op_mask |= IMG_OP_LOD;
                op_args.push(lod_f);
            }
            if has_grad {
                op_mask |= IMG_OP_GRAD;
                let ddx_v = self.indexed_pack_fvec(&ddx_arr[..spatial]);
                let ddy_v = self.indexed_pack_fvec(&ddy_arr[..spatial]);
                op_args.push(ddx_v);
                op_args.push(ddy_v);
            }
            if let Some(co) = const_off_id {
                op_mask |= IMG_OP_CONST_OFFSET;
                op_args.push(co);
            }
            if has_min_lod && (!explicit || has_grad) {
                self.b.add_capability(CAP_MIN_LOD);
                op_mask |= IMG_OP_MIN_LOD;
                op_args.push(min_lod_f);
            }

            if is_shadow {
                let spv_op = if explicit {
                    OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD
                } else {
                    OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD
                };
                let mut ops = vec![si, coord_v, dref_f];
                if op_mask != IMG_OP_NONE {
                    ops.push(op_mask);
                    ops.extend_from_slice(&op_args);
                }
                let s_f = self.b.emit_res(spv_op, f32_ty, &ops);
                let z_f = self.b.const_f32(0.0);
                let v4 = self.b.composite_construct(vec4_ty, &[s_f, z_f, z_f, z_f]);
                self.b.bitcast(uvec4_ty, v4)
            } else {
                let spv_op = if explicit {
                    OP_IMAGE_SAMPLE_EXPLICIT_LOD
                } else {
                    OP_IMAGE_SAMPLE_IMPLICIT_LOD
                };
                let mut ops = vec![si, coord_v];
                if op_mask != IMG_OP_NONE {
                    ops.push(op_mask);
                    ops.extend_from_slice(&op_args);
                }
                let r = self.b.emit_res(spv_op, ret_vec4_ty, &ops);
                if ret_vec4_ty == uvec4_ty {
                    r
                } else {
                    self.b.bitcast(uvec4_ty, r)
                }
            }
        }
    }

    fn indexed_normalize_texels(
        &mut self,
        img: u32,
        sdim: u32,
        coord: &mut [u32; 4],
        mut grads: Option<(&mut [u32; 4], &mut [u32; 4])>,
        offset_packed: Option<u32>,
    ) -> u32 {
        self.b.add_capability(CAP_IMAGE_QUERY);
        let level_zero = self.b.const_u32(0);
        let size_count = sdim_query_size_count(sdim);
        let size_ty = self.indexed_uvec_ty(size_count);
        let size = self
            .b
            .emit_res(OP_IMAGE_QUERY_SIZE_LOD, size_ty, &[img, level_zero]);
        let is_cube = matches!(sdim, SDIM_CUBE | SDIM_CUBE_ARRAY);
        let axes = if is_cube { 2 } else { sdim_spatial_count(sdim) };
        let face_offset = offset_packed
            .filter(|_| is_cube)
            .map(|packed| self.indexed_dyn_offset_ivec(packed, 2));
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let one = self.b.const_f32(1.0);
        for (axis, coordinate) in coord.iter_mut().take(axes).enumerate() {
            if let Some(offset) = face_offset {
                let i32_ty = self.b.ty_i32();
                let offset = self.b.composite_extract(i32_ty, offset, axis as u32);
                let offset = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[offset]);
                *coordinate = self.b.emit_res(OP_F_ADD, f32_ty, &[*coordinate, offset]);
            }
            let extent = if size_count == 1 {
                size
            } else {
                self.b.composite_extract(u32_ty, size, axis as u32)
            };
            let extent_f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[extent]);
            let extent_f = self.b.glsl(f32_ty, GLSL_F_MAX, &[extent_f, one]);
            *coordinate = self.b.emit_res(OP_F_DIV, f32_ty, &[*coordinate, extent_f]);
            if let Some((ddx, ddy)) = grads.as_mut() {
                ddx[axis] = self.b.emit_res(OP_F_DIV, f32_ty, &[ddx[axis], extent_f]);
                ddy[axis] = self.b.emit_res(OP_F_DIV, f32_ty, &[ddy[axis], extent_f]);
            }
        }
        if is_cube {
            let u = self.b.emit_res(OP_F_ADD, f32_ty, &[coord[0], one]);
            let v = self.b.emit_res(OP_F_ADD, f32_ty, &[coord[1], one]);
            let face_grads = grads
                .as_ref()
                .map(|(ddx, ddy)| ([ddx[0], ddx[1]], [ddy[0], ddy[1]]));
            let (dir, layer, direction_grads) =
                self.indexed_invert_cube_coords(u, v, coord[2], face_grads);
            *coord = [dir[0], dir[1], dir[2], layer];
            if let (Some((ddx, ddy)), Some((gx, gy))) = (grads, direction_grads) {
                ddx[..3].copy_from_slice(&gx);
                ddy[..3].copy_from_slice(&gy);
            }
        }
        size
    }

    fn indexed_emit_srv_resinfo(
        &mut self,
        sdim: u32,
        img_h: &DecodedImgHandle,
        lod_u: u32,
        non_uniform: bool,
        res_var: u32,
    ) {
        let lbl_f32 = self.b.alloc_id();
        let lbl_u32 = self.b.alloc_id();
        let lbl_i32 = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.switch(
            img_h.num_class,
            lbl_f32,
            &[(NUM_U32, lbl_u32), (NUM_I32, lbl_i32)],
        );

        let u32_ty = self.b.ty_u32();
        let uvec4_ty = self.b.ty_uvec4();
        let zero = self.b.const_u32(0);
        let is_ms = matches!(sdim, SDIM_2DMS | SDIM_2DMS_ARRAY);
        let sz_n = sdim_query_size_count(sdim);
        let sz_ty = self.indexed_uvec_ty(sz_n);

        for (lbl, nc) in [
            (lbl_f32, NUM_F32),
            (lbl_u32, NUM_U32),
            (lbl_i32, NUM_I32),
        ] {
            self.b.label(lbl);
            self.invalidate_cache();
            let (img, _) = self.indexed_load_sampled_image(nc, sdim, img_h.srv_slot, non_uniform);
            let sz = if is_ms {
                self.b.emit_res(OP_IMAGE_QUERY_SIZE, sz_ty, &[img])
            } else {
                self.b.emit_res(OP_IMAGE_QUERY_SIZE_LOD, sz_ty, &[img, lod_u])
            };
            let w_comp = if is_ms {
                self.b.emit_res(OP_IMAGE_QUERY_SAMPLES, u32_ty, &[img])
            } else {
                self.b.emit_res(OP_IMAGE_QUERY_LEVELS, u32_ty, &[img])
            };
            let c0 = if sz_n == 1 { sz } else { self.b.composite_extract(u32_ty, sz, 0) };
            let c1 = if sz_n > 1 { self.b.composite_extract(u32_ty, sz, 1) } else { zero };
            let c2 = if sz_n > 2 { self.b.composite_extract(u32_ty, sz, 2) } else { zero };
            let v4 = self.b.composite_construct(uvec4_ty, &[c0, c1, c2, w_comp]);
            self.b.store(res_var, v4);
            self.b.branch(merge);
        }

        self.b.label(merge);
        self.invalidate_cache();
    }

    fn indexed_emit_uav_resinfo(
        &mut self,
        udim: u32,
        img_h: &DecodedImgHandle,
        non_uniform: bool,
        res_var: u32,
    ) {
        let lbl_f32 = self.b.alloc_id();
        let lbl_u32 = self.b.alloc_id();
        let lbl_i32 = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.switch(
            img_h.num_class,
            lbl_f32,
            &[(NUM_U32, lbl_u32), (NUM_I32, lbl_i32)],
        );

        let u32_ty = self.b.ty_u32();
        let uvec4_ty = self.b.ty_uvec4();
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let is_ms = matches!(udim, UDIM_2DMS | UDIM_2DMS_ARRAY);
        let sz_n = udim_coord_count(udim);
        let sz_ty = self.indexed_uvec_ty(sz_n);

        for (lbl, ufam) in [
            (lbl_f32, UFAM_F32_UNKNOWN),
            (lbl_u32, UFAM_U32_UNKNOWN),
            (lbl_i32, UFAM_I32_UNKNOWN),
        ] {
            self.b.label(lbl);
            self.invalidate_cache();
            let img = self.indexed_load_storage_image(ufam, udim, img_h.uav_slot, non_uniform);
            let sz = self.b.emit_res(OP_IMAGE_QUERY_SIZE, sz_ty, &[img]);
            let w_comp = if is_ms {
                self.b.emit_res(OP_IMAGE_QUERY_SAMPLES, u32_ty, &[img])
            } else {
                one
            };
            let c0 = if sz_n == 1 { sz } else { self.b.composite_extract(u32_ty, sz, 0) };
            let c1 = if sz_n > 1 { self.b.composite_extract(u32_ty, sz, 1) } else { zero };
            let c2 = if sz_n > 2 { self.b.composite_extract(u32_ty, sz, 2) } else { zero };
            let v4 = self.b.composite_construct(uvec4_ty, &[c0, c1, c2, w_comp]);
            self.b.store(res_var, v4);
            self.b.branch(merge);
        }

        self.b.label(merge);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_query_lod(
        &mut self,
        sdim: u32,
        img_h: &DecodedImgHandle,
        samp_slot: u32,
        rsrc_non_uniform: bool,
        samp_non_uniform: bool,
        mut coord_arr: [u32; 4],
        texels: bool,
        res_var: u32,
    ) {
        let f32_ty = self.b.ty_f32();
        let vec2_ty = self.b.ty_vec2_f32();
        let vec4_ty = self.b.ty_vec4_f32();
        let z_f = self.b.const_f32(0.0);
        let non_uniform = rsrc_non_uniform || samp_non_uniform;

        let (img, img_ty) = self.indexed_load_sampled_image(NUM_F32, sdim, img_h.srv_slot, rsrc_non_uniform);
        if texels {
            self.indexed_normalize_texels(img, sdim, &mut coord_arr, None, None);
        }
        let samp = self.indexed_load_sampler(samp_slot, samp_non_uniform);
        let si = self.indexed_make_sampled_image(img, img_ty, samp, non_uniform);
        let spatial = sdim_spatial_count(sdim);
        let coord_v = self.indexed_pack_fvec(&coord_arr[..spatial]);
        let lod2 = self.b.emit_res(OP_IMAGE_QUERY_LOD, vec2_ty, &[si, coord_v]);
        let l0 = self.b.composite_extract(f32_ty, lod2, 0);
        let l1 = self.b.composite_extract(f32_ty, lod2, 1);
        let v4 = self.b.composite_construct(vec4_ty, &[l0, l1, z_f, z_f]);
        self.b.store(res_var, v4);
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_fetch_dispatch(
        &mut self,
        sdim: u32,
        img_h: &DecodedImgHandle,
        non_uniform: bool,
        coord_arr: [u32; 4],
        lod_or_sample: u32,
        is_ms: bool,
        res_var: u32,
    ) {
        let lbl_f32 = self.b.alloc_id();
        let lbl_u32 = self.b.alloc_id();
        let lbl_i32 = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.switch(
            img_h.num_class,
            lbl_f32,
            &[(NUM_U32, lbl_u32), (NUM_I32, lbl_i32)],
        );

        let coord_n = sdim_fetch_coord_count(sdim);
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let f32_ty = self.b.ty_f32();
        let uvec4_ty = self.b.ty_uvec4();

        for (lbl, nc) in [
            (lbl_f32, NUM_F32),
            (lbl_u32, NUM_U32),
            (lbl_i32, NUM_I32),
        ] {
            self.b.label(lbl);
            self.invalidate_cache();
            let (img, _) = self.indexed_load_sampled_image(nc, sdim, img_h.srv_slot, non_uniform);
            let coord_v = self.indexed_pack_ivec(&coord_arr[..coord_n]);
            let ret_elem = match nc {
                NUM_U32 => u32_ty,
                NUM_I32 => i32_ty,
                _ => f32_ty,
            };
            let ret_ty = self.b.ty_vec(ret_elem, 4);
            let mask = if is_ms { IMG_OP_SAMPLE } else { IMG_OP_LOD };
            let r = self
                .b
                .emit_res(OP_IMAGE_FETCH, ret_ty, &[img, coord_v, mask, lod_or_sample]);
            let r_u4 = if ret_ty == uvec4_ty {
                r
            } else {
                self.b.bitcast(uvec4_ty, r)
            };
            self.b.store(res_var, r_u4);
            self.b.branch(merge);
        }

        self.b.label(merge);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_uav_read_dispatch(
        &mut self,
        udim: u32,
        img_h: &DecodedImgHandle,
        non_uniform: bool,
        coord_arr: [u32; 4],
        sample: u32,
        is_ms: bool,
        res_var: u32,
    ) {
        self.b.add_capability(CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT);
        let lbl_f32 = self.b.alloc_id();
        let lbl_u32 = self.b.alloc_id();
        let lbl_i32 = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.switch(
            img_h.num_class,
            lbl_f32,
            &[(NUM_U32, lbl_u32), (NUM_I32, lbl_i32)],
        );

        let coord_n = udim_coord_count(udim);
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let f32_ty = self.b.ty_f32();
        let uvec4_ty = self.b.ty_uvec4();

        for (lbl, ufam, ret_elem) in [
            (lbl_f32, UFAM_F32_UNKNOWN, f32_ty),
            (lbl_u32, UFAM_U32_UNKNOWN, u32_ty),
            (lbl_i32, UFAM_I32_UNKNOWN, i32_ty),
        ] {
            self.b.label(lbl);
            self.invalidate_cache();
            let img = self.indexed_load_storage_image(ufam, udim, img_h.uav_slot, non_uniform);
            let coord_v = self.indexed_pack_ivec(&coord_arr[..coord_n]);
            let ret_ty = self.b.ty_vec(ret_elem, 4);
            let r = if is_ms {
                self.b
                    .emit_res(OP_IMAGE_READ, ret_ty, &[img, coord_v, IMG_OP_SAMPLE, sample])
            } else {
                self.b.emit_res(OP_IMAGE_READ, ret_ty, &[img, coord_v])
            };
            let r_u4 = if ret_ty == uvec4_ty {
                r
            } else {
                self.b.bitcast(uvec4_ty, r)
            };
            self.b.store(res_var, r_u4);
            self.b.branch(merge);
        }

        self.b.label(merge);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_uav_write_dispatch(
        &mut self,
        udim: u32,
        img_h: &DecodedImgHandle,
        non_uniform: bool,
        coord_arr: [u32; 4],
        sample: u32,
        is_ms: bool,
        data_f4: u32,
    ) {
        self.b.add_capability(CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT);
        let lbl_f32 = self.b.alloc_id();
        let lbl_u32 = self.b.alloc_id();
        let lbl_i32 = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.switch(
            img_h.num_class,
            lbl_f32,
            &[(NUM_U32, lbl_u32), (NUM_I32, lbl_i32)],
        );

        let coord_n = udim_coord_count(udim);
        let uvec4_ty = self.b.ty_uvec4();
        let ivec4_ty = self.b.ty_ivec4();

        for (lbl, ufam, kind) in [
            (lbl_f32, UFAM_F32_UNKNOWN, 0u32),
            (lbl_u32, UFAM_U32_UNKNOWN, 1u32),
            (lbl_i32, UFAM_I32_UNKNOWN, 2u32),
        ] {
            self.b.label(lbl);
            self.invalidate_cache();
            let img = self.indexed_load_storage_image(ufam, udim, img_h.uav_slot, non_uniform);
            let coord_v = self.indexed_pack_ivec(&coord_arr[..coord_n]);
            let val = match kind {
                1 => self.b.bitcast(uvec4_ty, data_f4),
                2 => self.b.bitcast(ivec4_ty, data_f4),
                _ => data_f4,
            };
            if is_ms {
                self.b
                    .emit(OP_IMAGE_WRITE, &[img, coord_v, val, IMG_OP_SAMPLE, sample]);
            } else {
                self.b.emit(OP_IMAGE_WRITE, &[img, coord_v, val]);
            }
            self.b.branch(merge);
        }

        self.b.label(merge);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_uav_atomic(
        &mut self,
        udim: u32,
        img_h: &DecodedImgHandle,
        non_uniform: bool,
        coord_arr: [u32; 4],
        sample_u: u32,
        op_kind: u32,
        data0: u32,
        data1: u32,
        res_var: u32,
    ) {
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let bool_ty = self.b.ty_bool();
        let c_i32 = self.b.const_u32(NUM_I32);
        let is_sint_view = self.b.emit_res(OP_I_EQUAL, bool_ty, &[img_h.num_class, c_i32]);

        let sint_lbl = self.b.alloc_id();
        let uint_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(is_sint_view, sint_lbl, uint_lbl);

        self.b.label(sint_lbl);
        self.invalidate_cache();
        let r_i = self.indexed_emit_uav_atomic_typed(
            UFAM_R32I,
            i32_ty,
            udim,
            img_h.atomic_slot,
            non_uniform,
            coord_arr,
            sample_u,
            op_kind,
            data0,
            data1,
        );
        let r_i_u = self.b.bitcast(u32_ty, r_i);
        self.b.store(res_var, r_i_u);
        self.b.branch(merge_lbl);

        self.b.label(uint_lbl);
        self.invalidate_cache();
        let r_u = self.indexed_emit_uav_atomic_typed(
            UFAM_R32UI,
            u32_ty,
            udim,
            img_h.atomic_slot,
            non_uniform,
            coord_arr,
            sample_u,
            op_kind,
            data0,
            data1,
        );
        self.b.store(res_var, r_u);
        self.b.branch(merge_lbl);

        self.b.label(merge_lbl);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_emit_uav_atomic_typed(
        &mut self,
        ufam: u32,
        elem_ty: u32,
        udim: u32,
        atomic_slot: u32,
        non_uniform: bool,
        coord_arr: [u32; 4],
        sample_u: u32,
        op_kind: u32,
        data0_u: u32,
        data1_u: u32,
    ) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let coord_n = udim_coord_count(udim);
        let (img_ptr, _) = self.indexed_storage_image_ptr(ufam, udim, atomic_slot, non_uniform);
        let coord_v = self.indexed_pack_ivec(&coord_arr[..coord_n]);
        let texel_ptr_ty = self.b.ty_ptr(SC_IMAGE, elem_ty);
        let texel_ptr = self
            .b
            .emit_res(OP_IMAGE_TEXEL_POINTER, texel_ptr_ty, &[img_ptr, coord_v, sample_u]);
        if non_uniform {
            self.b.decorate(texel_ptr, DEC_NON_UNIFORM, &[]);
        }

        let scope = self.b.const_u32(SCOPE_DEVICE);
        let sem = self.b.const_u32(MEM_SEM_NONE);
        let to_elem = |ctx: &mut Self, u: u32| {
            if elem_ty == u32_ty { u } else { ctx.b.bitcast(elem_ty, u) }
        };

        if matches!(
            op_kind,
            RAW_DESC_ATOMIC_FADD | RAW_DESC_ATOMIC_FMIN | RAW_DESC_ATOMIC_FMAX
        ) {
            let zero_u = self.b.const_u32(0);
            let zero_e = to_elem(self, zero_u);
            let arg_f = self.b.bitcast(f32_ty, data0_u);
            let old_var = self.b.temp_var(elem_ty, zero_e);
            let init = self.b.emit_res(OP_ATOMIC_OR, elem_ty, &[texel_ptr, scope, sem, zero_e]);
            self.b.store(old_var, init);

            let hdr = self.b.alloc_id();
            let body = self.b.alloc_id();
            let cont = self.b.alloc_id();
            let merge = self.b.alloc_id();
            self.b.branch(hdr);
            self.b.label(hdr);
            self.b.loop_merge(merge, cont);
            self.b.branch(body);

            self.b.label(body);
            self.invalidate_cache();
            let cur = self.b.load(elem_ty, old_var);
            let cur_f = self.b.bitcast(f32_ty, cur);
            let next_f = match op_kind {
                RAW_DESC_ATOMIC_FMIN => self.b.glsl(f32_ty, GLSL_F_MIN, &[cur_f, arg_f]),
                RAW_DESC_ATOMIC_FMAX => self.b.glsl(f32_ty, GLSL_F_MAX, &[cur_f, arg_f]),
                _ => self.b.emit_res(OP_F_ADD, f32_ty, &[cur_f, arg_f]),
            };
            let next_e = self.b.bitcast(elem_ty, next_f);
            let prev = self.b.emit_res(
                OP_ATOMIC_COMPARE_EXCHANGE,
                elem_ty,
                &[texel_ptr, scope, sem, sem, next_e, cur],
            );
            self.b.store(old_var, prev);
            let done = self.b.emit_res(OP_I_EQUAL, bool_ty, &[prev, cur]);
            self.b.branch_cond(done, merge, cont);

            self.b.label(cont);
            self.b.branch(hdr);

            self.b.label(merge);
            self.invalidate_cache();
            return self.b.load(elem_ty, old_var);
        }

        let d0 = to_elem(self, data0_u);
        if op_kind == RAW_DESC_ATOMIC_CMPSWAP {
            let d1 = to_elem(self, data1_u);
            return self.b.emit_res(
                OP_ATOMIC_COMPARE_EXCHANGE,
                elem_ty,
                &[texel_ptr, scope, sem, sem, d1, d0],
            );
        }
        let spv_op = match op_kind {
            RAW_DESC_ATOMIC_SWAP => OP_ATOMIC_EXCHANGE,
            RAW_DESC_ATOMIC_ADD => OP_ATOMIC_I_ADD,
            RAW_DESC_ATOMIC_SUB => OP_ATOMIC_I_SUB,
            RAW_DESC_ATOMIC_SMIN => OP_ATOMIC_S_MIN,
            RAW_DESC_ATOMIC_UMIN => OP_ATOMIC_U_MIN,
            RAW_DESC_ATOMIC_SMAX => OP_ATOMIC_S_MAX,
            RAW_DESC_ATOMIC_UMAX => OP_ATOMIC_U_MAX,
            RAW_DESC_ATOMIC_AND => OP_ATOMIC_AND,
            RAW_DESC_ATOMIC_OR => OP_ATOMIC_OR,
            RAW_DESC_ATOMIC_XOR => OP_ATOMIC_XOR,
            _ => OP_ATOMIC_I_ADD,
        };
        self.b.emit_res(spv_op, elem_ty, &[texel_ptr, scope, sem, d0])
    }

    #[allow(clippy::too_many_arguments)]
    fn indexed_gather_at_level(
        &mut self,
        img: u32,
        si: u32,
        sdim: u32,
        coord_arr: &[u32; 4],
        lod_f: u32,
        offset_packed: Option<u32>,
        gather_comp: i32,
        is_shadow: bool,
        dref_f: u32,
        ret_elem_ty: u32,
    ) -> u32 {
        self.b.add_capability(CAP_IMAGE_QUERY);
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let uvec4_ty = self.b.ty_uvec4();
        let half = self.b.const_f32(0.5);
        let f0 = self.b.const_f32(0.0);
        let u1 = self.b.const_u32(1);

        let zero_words = self.b.const_u32(0);
        let [w2, w3] = self.indexed_samp_lod.unwrap_or([zero_words; 2]);
        let c0 = self.b.const_u32(0);
        let c12 = self.b.const_u32(12);
        let c14 = self.b.const_u32(14);
        let c31 = self.b.const_u32(31);
        let inv256 = self.b.const_f32(1.0 / 256.0);
        let u48 = |this: &mut Self, at: u32| {
            let raw = this.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w2, at, c12]);
            let f = this.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[raw]);
            this.b.emit_res(OP_F_MUL, f32_ty, &[f, inv256])
        };
        let min_lod = u48(self, c0);
        let max_lod = u48(self, c12);
        let bias_u = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[w3, c0, c14]);
        let bias_i = self.b.bitcast(i32_ty, bias_u);
        let bias = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[bias_i]);
        let bias = self.b.emit_res(OP_F_MUL, f32_ty, &[bias, inv256]);
        let unnorm_bit = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, c31, u1]);
        let bool_ty = self.b.ty_bool();
        let unnorm = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[unnorm_bit, c0]);

        let levels = self.b.emit_res(OP_IMAGE_QUERY_LEVELS, u32_ty, &[img]);
        let last = self.b.emit_res(OP_I_SUB, u32_ty, &[levels, u1]);
        let last_f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[last]);
        let lambda = self.b.emit_res(OP_F_ADD, f32_ty, &[lod_f, bias]);
        let lambda = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[lambda, min_lod, max_lod]);
        let lambda = match self.indexed_view_min_lod {
            Some(w4) => {
                let raw = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w4, c0, c12]);
                let f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[raw]);
                let view_min = self.b.emit_res(OP_F_MUL, f32_ty, &[f, inv256]);
                self.b.glsl(f32_ty, GLSL_N_MAX, &[lambda, view_min])
            }
            None => lambda,
        };
        let up = self.b.emit_res(OP_F_ADD, f32_ty, &[lambda, half]);
        let up = self.b.glsl(f32_ty, GLSL_CEIL, &[up]);
        let one_f = self.b.const_f32(1.0);
        let near = self.b.emit_res(OP_F_SUB, f32_ty, &[up, one_f]);
        let near = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[near, f0, last_f]);
        let near = self.b.select(f32_ty, unnorm, f0, near);
        let level = self.b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[near]);
        let sample_lod = self.b.emit_res(OP_F_SUB, f32_ty, &[near, bias]);
        let level_f = self.b.select(f32_ty, unnorm, f0, sample_lod);

        let sz_n = sdim_query_size_count(sdim);
        let sz_ty = self.indexed_uvec_ty(sz_n);
        let sz = self.b.emit_res(OP_IMAGE_QUERY_SIZE_LOD, sz_ty, &[img, level]);
        let mut first = [f0; 2];
        let mut size = [f0; 2];
        for (i, shift) in [0u32, 8].into_iter().enumerate() {
            let dim_u = self.b.composite_extract(u32_ty, sz, i as u32);
            let dim_f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[dim_u]);
            size[i] = self.b.select(f32_ty, unnorm, one_f, dim_f);
            let scaled = self.b.emit_res(OP_F_MUL, f32_ty, &[coord_arr[i], size[i]]);
            let scaled = self.b.emit_res(OP_F_SUB, f32_ty, &[scaled, half]);
            first[i] = self.b.glsl(f32_ty, GLSL_FLOOR, &[scaled]);
            if let Some(off_w) = offset_packed {
                let sh = self.b.const_u32(shift);
                let w6 = self.b.const_u32(6);
                let off_u = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[off_w, sh, w6]);
                let off_i = self.b.bitcast(i32_ty, off_u);
                let off_f = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[off_i]);
                first[i] = self.b.emit_res(OP_F_ADD, f32_ty, &[first[i], off_f]);
            }
        }
        let centre = |this: &mut Self, axis: usize, step: f32| {
            let c = this.b.const_f32(step + 0.5);
            let t = this.b.emit_res(OP_F_ADD, f32_ty, &[first[axis], c]);
            this.b.emit_res(OP_F_DIV, f32_ty, &[t, size[axis]])
        };
        let (u0, u1c, v0, v1) = (centre(self, 0, 0.0), centre(self, 0, 1.0), centre(self, 1, 0.0), centre(self, 1, 1.0));

        let ret_vec4_ty = self.b.ty_vec(ret_elem_ty, 4);
        let mut texels = [0u32; 4];
        for (k, (u, v)) in [(u0, v1), (u1c, v1), (u1c, v0), (u0, v0)].into_iter().enumerate() {
            let coord = if sdim == SDIM_2D_ARRAY {
                self.indexed_pack_fvec(&[u, v, coord_arr[2]])
            } else {
                self.indexed_pack_fvec(&[u, v])
            };
            texels[k] = if is_shadow {
                let r = self.b.emit_res(OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD, f32_ty, &[si, coord, dref_f, IMG_OP_LOD, level_f]);
                self.b.bitcast(u32_ty, r)
            } else {
                let r = self.b.emit_res(OP_IMAGE_SAMPLE_EXPLICIT_LOD, ret_vec4_ty, &[si, coord, IMG_OP_LOD, level_f]);
                let c = self.b.composite_extract(ret_elem_ty, r, gather_comp as u32);
                if ret_elem_ty == u32_ty { c } else { self.b.bitcast(u32_ty, c) }
            };
        }
        self.b.composite_construct(uvec4_ty, &texels)
    }

    fn indexed_uvec_ty(&mut self, count: usize) -> u32 {
        match count {
            1 => self.b.ty_u32(),
            2 => self.b.ty_uvec2(),
            3 => self.b.ty_uvec3(),
            _ => self.b.ty_uvec4(),
        }
    }

    fn indexed_pack_fvec(&mut self, comps: &[u32]) -> u32 {
        match comps.len() {
            1 => comps[0],
            2 => {
                let ty = self.b.ty_vec2_f32();
                self.b.composite_construct(ty, comps)
            }
            3 => {
                let ty = self.b.ty_vec3_f32();
                self.b.composite_construct(ty, comps)
            }
            _ => {
                let ty = self.b.ty_vec4_f32();
                self.b.composite_construct(ty, &comps[..4])
            }
        }
    }

    fn indexed_pack_ivec(&mut self, comps: &[u32]) -> u32 {
        match comps.len() {
            1 => comps[0],
            2 => {
                let ty = self.b.ty_ivec2();
                self.b.composite_construct(ty, comps)
            }
            3 => {
                let ty = self.b.ty_ivec3();
                self.b.composite_construct(ty, comps)
            }
            _ => {
                let ty = self.b.ty_ivec4();
                self.b.composite_construct(ty, &comps[..4])
            }
        }
    }

    fn indexed_const_offset_ivec(&mut self, packed: u32, spatial: usize) -> u32 {
        let s6 = |shift: u32| -> i32 {
            let v = ((packed >> shift) & 0x3F) as i32;
            if v & 0x20 != 0 { v | !0x3F } else { v }
        };
        match spatial {
            1 => self.b.const_i32(s6(0)),
            2 => {
                let a = self.b.const_i32(s6(0));
                let b = self.b.const_i32(s6(8));
                let ty = self.b.ty_ivec2();
                self.b.const_composite(ty, &[a, b])
            }
            _ => {
                let a = self.b.const_i32(s6(0));
                let b = self.b.const_i32(s6(8));
                let c = self.b.const_i32(s6(16));
                let ty = self.b.ty_ivec3();
                self.b.const_composite(ty, &[a, b, c])
            }
        }
    }

    fn indexed_dyn_offset_ivec(&mut self, packed_u: u32, spatial: usize) -> u32 {
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let w6 = self.b.const_u32(6);
        let mut comps = Vec::with_capacity(spatial);
        for shift in [0u32, 8, 16].into_iter().take(spatial) {
            let sh = self.b.const_u32(shift);
            let u = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[packed_u, sh, w6]);
            comps.push(self.b.bitcast(i32_ty, u));
        }
        self.indexed_pack_ivec(&comps)
    }
}

const fn sdim_spatial_count(sdim: u32) -> usize {
    match sdim {
        SDIM_1D | SDIM_1D_ARRAY => 1,
        SDIM_2D | SDIM_2D_ARRAY | SDIM_2DMS | SDIM_2DMS_ARRAY => 2,
        SDIM_3D | SDIM_CUBE | SDIM_CUBE_ARRAY => 3,
        _ => 2,
    }
}

const fn sdim_sample_coord_count(sdim: u32) -> usize {
    match sdim {
        SDIM_1D => 1,
        SDIM_2D | SDIM_1D_ARRAY => 2,
        SDIM_3D | SDIM_CUBE | SDIM_2D_ARRAY => 3,
        SDIM_CUBE_ARRAY => 4,
        _ => 2,
    }
}

const fn sdim_fetch_coord_count(sdim: u32) -> usize {
    match sdim {
        SDIM_1D => 1,
        SDIM_2D | SDIM_1D_ARRAY | SDIM_2DMS => 2,
        SDIM_3D | SDIM_2D_ARRAY | SDIM_2DMS_ARRAY => 3,
        _ => 2,
    }
}

const fn sdim_query_size_count(sdim: u32) -> usize {
    match sdim {
        SDIM_1D => 1,
        SDIM_2D | SDIM_2DMS | SDIM_CUBE | SDIM_1D_ARRAY => 2,
        SDIM_3D | SDIM_2D_ARRAY | SDIM_2DMS_ARRAY | SDIM_CUBE_ARRAY => 3,
        _ => 2,
    }
}

const fn udim_coord_count(udim: u32) -> usize {
    match udim {
        UDIM_1D => 1,
        UDIM_2D | UDIM_1D_ARRAY | UDIM_2DMS => 2,
        UDIM_3D | UDIM_2D_ARRAY | UDIM_2DMS_ARRAY => 3,
        _ => 2,
    }
}
