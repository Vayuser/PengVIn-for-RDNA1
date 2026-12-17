use crate::gfx10::{Encoding, Instruction, NULL, Operand};

use super::{HostGfx, ShaderStage, SpirvError};
use super::buffer_modes::KnownModes;
use super::lower::LoweringCtx;
use super::ops::*;
use super::salu::atomic_op_from_name;

pub(crate) fn vertex_buffer_load(name: &str) -> bool {
    name.contains("_load_")
}

#[derive(Clone, Copy)]
struct Checked {
    v: [u32; 4],
    base_va: u32,
    stride: u32,
    at: [u32; 3],
    soff_is_zero: bool,
    data_reg: u8,
    dwords: u8,
    rsrc_code: u8,
    known: KnownModes,
}

#[derive(Clone, Copy)]
enum SplitFormat {
    Packed(u32),
    Descriptor(u32),
}

pub(super) struct GuardedFormat {
    head: usize,
    source: usize,
    next: usize,
    site: usize,
    uses: Vec<usize>,
    pub(super) word: u8,
    pub(super) value: Option<TypedVSharp>,
    window: Option<MeshIndexWindow>,
}

#[derive(Clone, Copy)]
struct MeshIndexWindow {
    label: u32,
    descriptor: [u32; 4],
    last_index: u32,
    byte_end: u32,
}

#[derive(Clone, Copy)]
pub(super) struct TypedVSharp {
    split: SplitFormat,
    raw_w3: u32,
    channels: u32,
    last_byte: u32,
    align_mask: u32,
    bytes: u32,
    static_align_mask: Option<u32>,
    none: u32,
    filled_mask: Option<u32>,
}

#[derive(Clone, Copy)]
struct NativeUnaligned {
    aligned_w0: u32,
    adj_w1: u32,
    raw_records: u32,
    disp32: u32,
    unaligned: u32,
}

/// The card's formatted access: whether it takes this `V#`, the descriptor it reads, which components are filled, the channel count and why it misses.
type CardFormatted = (u32, u32, [Option<u32>; 4], u32, [Option<u32>; 4]);

#[derive(Clone, Copy)]
pub(crate) struct Bounds {
    gate: Option<u32>,
    limit: u32,
    checks_offset: Option<u32>,
    check_offset_const: bool,
    byte_off: u32,
    vertex: Option<(u32, u32, u32)>,
}

impl<'a> LoweringCtx<'a> {

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_buffer(
        &mut self,
        inst: &Instruction,
        name: &str,
        data: Option<Operand>,
        addr: Operand,
        rsrc: Operand,
        soffset: Operand,
        offset: u16,
        offen: bool,
        idxen: bool,
        format: Option<u8>,
        lds: bool,
    ) -> Result<(), SpirvError> {
        self.lower_buffer_access(inst, name, data, addr, rsrc, soffset, offset, offen, idxen, format, lds)
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_buffer_access(
        &mut self,
        inst: &Instruction,
        name: &str,
        data: Option<Operand>,
        addr: Operand,
        rsrc: Operand,
        soffset: Operand,
        offset: u16,
        offen: bool,
        idxen: bool,
        format: Option<u8>,
        lds: bool,
    ) -> Result<(), SpirvError> {
        if name.ends_with("_inv") || name == "buffer_gl0_inv" || name == "buffer_gl1_inv" {
            return Ok(());
        }
        if lds && self.w64.plan.needs_lds_sync {
            if self.w64_lds_read {
                self.w64_lds_sync();
            }
            self.w64_lds_written = true;
        }
        let Operand::Scalar { code: rsrc_code, .. } = rsrc else {
            return Err(SpirvError::UnsupportedOpcode {
                offset: inst.offset,
                opcode: name.to_string(),
            });
        };

        let u32_ty = self.b.ty_u32();
        self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero32 = self.b.const_u32(0);

        let w0 = self.read_sgpr(rsrc_code);
        let w1 = self.read_sgpr(rsrc_code.saturating_add(1));
        let num_records = self.read_sgpr(rsrc_code.saturating_add(2));
        let w3 = self.read_sgpr(rsrc_code.saturating_add(3));

        let mut known = self.buffer_modes.get(&inst.offset).copied().unwrap_or_default();

        let mask16 = self.b.const_u32(0xFFFF);
        let hi16 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, mask16]);
        let base_va = self.pack_u64(w0, hi16);

        let c16 = self.b.const_u32(16);
        let stride = match known.stride {
            Some(s) => self.b.const_u32(s),
            None => {
                let mask14 = self.b.const_u32(0x3FFF);
                let w1_hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[w1, c16]);
                self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1_hi, mask14])
            }
        };

        let Operand::Vector { reg: addr_reg, .. } = addr else {
            return Err(SpirvError::UnsupportedOpcode {
                offset: inst.offset,
                opcode: name.to_string(),
            });
        };
        known.compact_vertex &= !self.is_shared_vgpr(addr_reg);
        let (vindex, voffset) = match (idxen, offen) {
            (true, true) => (
                self.read_vgpr(addr_reg),
                self.read_vgpr(addr_reg.saturating_add(1)),
            ),
            (true, false) => (self.read_vgpr(addr_reg), zero32),
            (false, true) => (zero32, self.read_vgpr(addr_reg)),
            (false, false) => (zero32, zero32),
        };
        let soff = self.read_op_u32(&soffset);
        if self.native_buffers()
            && !lds
            && let Some(Operand::Vector { reg: data_reg, dwords }) = data
            && (name.contains("_format_") || format.is_some() || name.starts_with("buffer_load_dword") || name.starts_with("buffer_store_dword"))
        {
            let soff_is_zero = matches!(soffset, Operand::Const(128) | Operand::Scalar { code: NULL, .. });
            if let Some(ring) = self.opts.card_check {
                let v = [w0, w1, num_records, w3];
                let access = Checked { v, base_va, stride, at: [vindex, voffset, soff], soff_is_zero, data_reg, dwords, rsrc_code, known };
                return self.checked_buffer(inst, name, [data, Some(addr), Some(rsrc), Some(soffset)], offset, offen, idxen, format, ring, access);
            }
            let v = [w0, w1, num_records, w3];
            self.native_buffer(name, data_reg, dwords, v, base_va, stride, [vindex, voffset, soff], soff_is_zero, offset, offen, idxen, format, rsrc_code, known);
            return Ok(());
        }
        if self.native_buffers()
            && let Some(op_kind) = buffer_atomic_op_kind(name)
            && let Some(Operand::Vector { reg: data_reg, .. }) = data
        {
            let v = [w0, w1, num_records, w3];
            let glc = inst.words.first().copied().unwrap_or(0) >> 14 & 1 != 0;
            self.native_buffer_atomic(op_kind, glc, data_reg, v, [vindex, voffset, soff], offset, offen, idxen, known);
            return Ok(());
        }
        let (elem_va, bounds) = self.buffer_bounds(name, [num_records, w3], base_va, stride, [vindex, voffset, soff], offset, idxen, lds, rsrc_code, known);
        let in_range_dyn = |ctx: &mut Self, e: u32| -> u32 { ctx.within(bounds, e) };
        let in_range = |ctx: &mut Self, end: u64| -> u32 {
            let e = ctx.b.const_u32(end as u32);
            in_range_dyn(ctx, e)
        };

        let active = self.exec_active();

        if lds {
            let whole = in_range(self, 4);
            let eff_cond = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, whole]);
            let m0 = self.read_sgpr(124);
            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(eff_cond, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            self.invalidate_cache();
            let loaded = self.phys_load_u32(elem_va);
            self.lds_access(m0, |ctx, lds_ptr| {
                ctx.b.store(lds_ptr, loaded);
                loaded
            });
            self.b.branch(merge_lbl);
            self.b.label(merge_lbl);
            self.invalidate_cache();
            return Ok(());
        }

        let Some(Operand::Vector {
            reg: data_reg,
            dwords,
        }) = data
        else {
            return Ok(());
        };

        if name.contains("_format_") || format.is_some() {
            let bytes = self.formatted_byte_count(w3, format);
            let whole = in_range_dyn(self, bytes);
            let eff_cond = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, whole]);
            let is_store = name.contains("_store_");
            let is_d16 = name.contains("_d16_");
            let d16_hi = name.contains("_d16_hi");
            let comps = format_comp_count(name);
            let asked = self.opts.card_range.is_none_or(|(from, to)| (from..to).contains(&(inst.offset as u32)));
            let by_index = idxen && !offen && offset == 0 && matches!(soffset, Operand::Const(128)) && !is_d16 && asked;
            let on_card = self.card_formatted([w0, w1, num_records, w3], base_va, stride, format, by_index, is_store);
            let card_arm = |ctx: &mut Self, body: &mut dyn FnMut(&mut Self, u32)| {
                on_card.map(|(ok, desc, _, _, why)| {
                    let card_lbl = ctx.b.alloc_id();
                    let full_lbl = ctx.b.alloc_id();
                    let merge = ctx.b.alloc_id();
                    ctx.b.selection_merge(merge);
                    ctx.b.branch_cond(ok, card_lbl, full_lbl);
                    ctx.b.label(card_lbl);
                    ctx.invalidate_cache();
                    body(ctx, desc);
                    ctx.b.branch(merge);
                    ctx.b.label(full_lbl);
                    ctx.invalidate_cache();
                    ctx.card_missed(why);
                    merge
                })
            };
            if is_store {
                let mut vals = [zero32; 4];
                let mut raw_halves = [zero32; 4];
                let ints = is_d16.then(|| {
                    let fmt = self.buffer_format(w3, format);
                    self.d16_ints(fmt)
                });
                for c in 0..comps {
                    vals[c] = if let Some((is_int, is_sint)) = ints {
                        let word = self.read_vgpr(data_reg.saturating_add((c / 2) as u8));
                        let f16_ty = self.b.ty_f16();
                        let u16_ty = self.b.ty_u16();
                        let f32_ty = self.b.ty_f32();
                        let shifted = if c % 2 == 1 || d16_hi {
                            self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[word, c16])
                        } else {
                            word
                        };
                        let h_u = self.b.emit_res(OP_U_CONVERT, u16_ty, &[shifted]);
                        let h = self.b.bitcast(f16_ty, h_u);
                        let f = self.b.emit_res(OP_F_CONVERT, f32_ty, &[h]);
                        let float = self.b.bitcast(u32_ty, f);
                        let unsigned = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[shifted, zero32, c16]);
                        raw_halves[c] = unsigned;
                        let signed = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[shifted, zero32, c16]);
                        let int = self.b.select(u32_ty, is_sint, signed, unsigned);
                        self.b.select(u32_ty, is_int, int, float)
                    } else {
                        self.read_vgpr(data_reg.saturating_add(c as u8))
                    };
                }
                let format_channels = on_card.map_or(zero32, |card| card.3);
                let card_merge = card_arm(self, &mut |ctx, desc| ctx.card_store(desc, vindex, &vals, comps, format_channels));
                let then_lbl = self.b.alloc_id();
                let merge_lbl = self.b.alloc_id();
                self.b.selection_merge(merge_lbl);
                self.b.branch_cond(eff_cond, then_lbl, merge_lbl);
                self.b.label(then_lbl);
                self.invalidate_cache();
                self.emit_formatted_store(elem_va, w3, format, &vals, comps, is_d16.then_some(raw_halves));
                self.b.branch(merge_lbl);
                self.b.label(merge_lbl);
                self.invalidate_cache();
                if let Some(merge) = card_merge {
                    self.b.branch(merge);
                    self.b.label(merge);
                    self.invalidate_cache();
                }
            } else {
                // RDNA2 buffer loads return zero out of range, except for explicit SEL_1.
                let straight = if on_card.is_none() && self.reads_cannot_fault() {
                    // an element not kept is read at title address 0, the arena's start, aligned for
                    // every size: never at an address the title did not give in range
                    let u64_ty = self.b.ty_u64();
                    let nowhere = self.b.const_u64(0);
                    let at = self.b.select(u64_ty, eff_cond, elem_va, nowhere);
                    let loaded = self.emit_formatted_load(at, w3, format, comps);
                    let outside = self.formatted_outside(w3, format, comps);
                    Some(std::array::from_fn::<u32, 4, _>(|c| {
                        if c < comps { self.b.select(u32_ty, eff_cond, loaded[c], outside[c]) } else { zero32 }
                    }))
                } else {
                    None
                };
                let mut out_vars = [0u32; 4];
                if straight.is_none() {
                    for var in out_vars.iter_mut().take(comps) {
                        *var = self.b.local_var(u32_ty);
                    }
                    let checked = self.opts.card_check.zip(on_card);
                    let card_merge = if checked.is_some() { None } else { Some(()) }.and_then(|()| card_arm(self, &mut |ctx, desc| {
                        let mut loaded = ctx.card_load(desc, vindex);
                        let filled = on_card.map_or([None; 4], |card| card.2);
                        if filled.iter().take(comps).any(Option::is_some) {
                            let inside = ctx.b.emit_res(OP_U_LESS_THAN, bool_ty, &[vindex, num_records]);
                            let outside = ctx.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[inside]);
                            for c in 0..comps {
                                if let Some(filled) = filled[c] {
                                    let clear = ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[filled, outside]);
                                    loaded[c] = ctx.b.select(u32_ty, clear, zero32, loaded[c]);
                                }
                            }
                        }
                        for c in 0..comps {
                            ctx.b.store(out_vars[c], loaded[c]);
                        }
                    }));
                    let then_lbl = self.b.alloc_id();
                    let oob_lbl = self.b.alloc_id();
                    let merge_lbl = self.b.alloc_id();
                    self.b.selection_merge(merge_lbl);
                    self.b.branch_cond(eff_cond, then_lbl, oob_lbl);
                    self.b.label(then_lbl);
                    self.invalidate_cache();
                    let loaded = self.emit_formatted_load(elem_va, w3, format, comps);
                    for c in 0..comps {
                        self.b.store(out_vars[c], loaded[c]);
                    }
                    self.b.branch(merge_lbl);
                    self.b.label(oob_lbl);
                    self.invalidate_cache();
                    let outside = self.formatted_outside(w3, format, comps);
                    for (c, &var) in out_vars.iter().take(comps).enumerate() {
                        self.b.store(var, outside[c]);
                    }
                    self.b.branch(merge_lbl);
                    self.b.label(merge_lbl);
                    self.invalidate_cache();
                    if let Some(merge) = card_merge {
                        self.b.branch(merge);
                        self.b.label(merge);
                        self.invalidate_cache();
                    }
                    if let Some((ring, (ok, desc, filled, _, _))) = checked {
                        let both = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[ok, active]);
                        let (card_lbl, card_end) = (self.b.alloc_id(), self.b.alloc_id());
                        self.b.selection_merge(card_end);
                        self.b.branch_cond(both, card_lbl, card_end);
                        self.b.label(card_lbl);
                        self.invalidate_cache();
                        let mut loaded = self.card_load(desc, vindex);
                        let inside = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[vindex, num_records]);
                        let outside = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[inside]);
                        let mut differs = self.b.const_bool(false);
                        let mut full = [zero32; 4];
                        for c in 0..comps {
                            if let Some(filled) = filled[c] {
                                let clear = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[filled, outside]);
                                loaded[c] = self.b.select(u32_ty, clear, zero32, loaded[c]);
                            }
                            full[c] = self.b.load(u32_ty, out_vars[c]);
                            let ne = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[loaded[c], full[c]]);
                            differs = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[differs, ne]);
                            if self.opts.card_check_takes {
                                self.b.store(out_vars[c], loaded[c]);
                            }
                        }
                        self.card_check_record(ring, differs, &mut |ctx| {
                            let code_at = ctx.b.const_u32(inst.offset as u32);
                            let one = ctx.b.const_u32(1);
                            let in_range = ctx.b.select(u32_ty, eff_cond, one, zero32);
                            let again = ctx.phys_load_u32(elem_va);
                            let program = ctx.b.const_u32(ctx.opts.card_check_program);
                            [code_at, vindex, loaded[0], full[0], w0, w1, num_records, w3, in_range, again, program, zero32]
                        });
                        self.b.branch(card_end);
                        self.b.label(card_end);
                        self.invalidate_cache();
                    }
                }
                let out = |ctx: &mut Self, c: usize| match straight {
                    Some(vals) => vals[c],
                    None => ctx.b.load(u32_ty, out_vars[c]),
                };

                if is_d16 {
                    // Each channel narrowed to a half in integer arithmetic, the same on every
                    // driver, by the interpreter's rules (`d16_load_half`, measured on RDNA2).
                    let fmt = self.buffer_format(w3, format);
                    let entry = self.format_entry(fmt);
                    let nfmt = self.entry_field(entry, 24, 3);
                    let regs = comps.div_ceil(2);
                    // `d16_hi_x` puts its half in the high half and keeps the low half: RDNA2
                    // (GFX1036).
                    if name.contains("_d16_hi_") {
                        let a_u = out(self, 0);
                        let half = self.d16_load_half(a_u, nfmt);
                        let held = self.read_vgpr(data_reg);
                        let packed = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[held, half, c16, c16]);
                        self.write_vgpr(data_reg, packed);
                        return Ok(());
                    }
                    for r in 0..regs {
                        let reg = data_reg.saturating_add(r as u8);
                        let a_u = out(self, r * 2);
                        let low = self.d16_load_half(a_u, nfmt);
                        let high = if r * 2 + 1 < comps {
                            let b_u = out(self, r * 2 + 1);
                            self.d16_load_half(b_u, nfmt)
                        } else {
                            let held = self.read_vgpr(reg);
                            self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[held, c16])
                        };
                        let packed = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[low, high, c16, c16]);
                        self.write_vgpr(reg, packed);
                    }
                } else {
                    for c in 0..comps {
                        let val = out(self, c);
                        self.write_vgpr(data_reg.saturating_add(c as u8), val);
                    }
                }
            }
            return Ok(());
        }

        if name.starts_with("buffer_atomic_") {
            let wide = name.ends_with("_x2") || name.contains("_x2") || name.ends_with("cmpswap_x2");
            let whole = in_range(self, if wide { 8 } else { 4 });
            let eff_cond = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, whole]);
            self.lower_phys_atomic(
                name,
                eff_cond,
                elem_va,
                data_reg,
                dwords,
                true,
                inst.words.first().copied().unwrap_or(0) >> 14 & 1 != 0,
            )?;
            return Ok(());
        }

        let count = mem_dword_count(name, dwords) as usize;
        let ends: Vec<u64> = if name.contains("byte") {
            vec![1]
        } else if name.contains("short") {
            vec![2]
        } else {
            (1..=count as u64).map(|k| 4 * k).collect()
        };
        if name.starts_with("buffer_store_") {
            self.lower_phys_store_guarded(name, active, elem_va, data_reg, dwords, Some((bounds, &ends)))?;
        } else {
            self.lower_phys_load_guarded(name, active, elem_va, data_reg, dwords, Some((bounds, &ends)))?;
        }
        Ok(())
    }

    fn vertex_buffer_extent(&mut self, rsrc: u8) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let table = self.vertex_table_pointer();
        let address = self.vertex_sgpr_origin(rsrc);
        let displacement = self.b.emit_res(OP_I_SUB, u64_ty, &[address, table]);
        let first = self.b.const_u64(0);
        let table_bytes = self.b.const_u64(16 * u64::from(crate::native::VERTEX_TABLE_ENTRIES));
        let low_bits = self.b.const_u64(15);
        let nonzero = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[table, first]);
        let in_table = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[displacement, table_bytes]);
        let tail = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[displacement, low_bits]);
        let aligned = self.b.emit_res(OP_I_EQUAL, bool_ty, &[tail, first]);
        let both = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[nonzero, in_table]);
        let mut is_ia = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[both, aligned]);
        for k in 1..4 {
            let place = self.b.const_u64(4 * u64::from(k));
            let expected = self.b.emit_res(OP_I_ADD, u64_ty, &[address, place]);
            let other = self.vertex_sgpr_origin(rsrc.saturating_add(k));
            let equal = self.b.emit_res(OP_I_EQUAL, bool_ty, &[other, expected]);
            is_ia = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_ia, equal]);
        }
        let zero = self.b.const_u32(0);
        let extent = self.b.local_var_init(u32_ty, zero);
        self.b.store(extent, zero);
        let read = self.b.alloc_id();
        let next = self.b.alloc_id();
        self.b.selection_merge(next);
        self.b.branch_cond(is_ia, read, next);
        self.b.label(read);
        let shift = self.b.const_u32(2);
        let at = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[displacement, shift]);
        let sidecar = self.b.emit_res(OP_I_ADD, u64_ty, &[table, table_bytes]);
        let at = self.b.emit_res(OP_I_ADD, u64_ty, &[sidecar, at]);
        let value = self.vertex_extent_load(at);
        self.b.store(extent, value);
        self.b.branch(next);
        self.b.label(next);
        self.invalidate_cache();
        (is_ia, self.b.load(u32_ty, extent))
    }

    #[allow(clippy::too_many_arguments)]
    fn buffer_bounds(
        &mut self,
        name: &str,
        [num_records, w3]: [u32; 2],
        base_va: u32,
        stride: u32,
        [vindex, voffset, soff]: [u32; 3],
        offset: u16,
        idxen: bool,
        lds: bool,
        rsrc_code: u8,
        known: KnownModes,
    ) -> (u32, Bounds) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero32 = self.b.const_u32(0);
        let inst_off = self.b.const_u32(u32::from(offset));
        let local_off = self.b.emit_res(OP_I_ADD, u32_ty, &[voffset, inst_off]);
        let byte_off = self.b.emit_res(OP_I_ADD, u32_ty, &[local_off, soff]);

        let off64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[byte_off]);
        let (idx_bytes, elem_va) = if known.stride == Some(0) {
            (None, self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, off64]))
        } else {
            let idx64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[vindex]);
            let stride64 = match known.stride {
                Some(s) => self.b.const_u64(u64::from(s)),
                None => self.b.emit_res(OP_U_CONVERT, u64_ty, &[stride]),
            };
            let idx_bytes = self.b.emit_res(OP_I_MUL, u64_ty, &[idx64, stride64]);
            let a1 = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, idx_bytes]);
            (Some(idx_bytes), self.b.emit_res(OP_I_ADD, u64_ty, &[a1, off64]))
        };

        let has_records = |ctx: &mut Self| ctx.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[num_records, zero32]);
        let idx_ok = |ctx: &mut Self| {
            if idxen {
                ctx.b.emit_res(OP_U_LESS_THAN, bool_ty, &[vindex, num_records])
            } else {
                has_records(ctx)
            }
        };
        let (gate, limit, checks_offset, check_offset_const, check_off) = if let Some(mode) = known.oob_select {
            match mode {
                0 => (Some(idx_ok(self)), stride, None, true, local_off),
                2 => (Some(has_records(self)), self.b.const_u32(u32::MAX), None, false, byte_off),
                3 => (None, num_records, None, true, byte_off),
                _ => (Some(idx_ok(self)), self.b.const_u32(u32::MAX), None, false, byte_off),
            }
        } else {
            let c28 = self.b.const_u32(28);
            let c2 = self.b.const_u32(2);
            let oob = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, c28, c2]);
            let mode = |ctx: &mut Self, v: u32| {
                let k = ctx.b.const_u32(v);
                ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[oob, k])
            };
            let is_swo = mode(self, 0);
            let is_disabled = mode(self, 2);
            let is_raw = mode(self, 3);
            let has_records = has_records(self);
            let idx_ok = if idxen {
                self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[vindex, num_records])
            } else {
                has_records
            };
            let t = self.b.const_bool(true);
            let gate = self.b.select(bool_ty, is_disabled, has_records, idx_ok);
            let gate = self.b.select(bool_ty, is_raw, t, gate);
            let max = self.b.const_u32(u32::MAX);
            let limit = self.b.select(u32_ty, is_swo, stride, max);
            let limit = self.b.select(u32_ty, is_raw, num_records, limit);
            let checks_offset = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is_raw, is_swo]);
            let check_off = self.b.select(u32_ty, is_swo, local_off, byte_off);
            (Some(gate), limit, Some(checks_offset), false, check_off)
        };
        // RDNA2: an access of `end` bytes at `check_off` is in range only whole (`check_off + end <= limit`).
        // OOB_SELECT 0 checks `voffset + inst_offset` against `stride`; 3 checks it plus `soffset` against `num_records`.
        let vertex = if self.vertex_extents() && idxen && !lds && vertex_buffer_load(name) {
            let (is_ia, extent) = self.vertex_buffer_extent(rsrc_code);
            let v = self.b.emit_res(OP_U_CONVERT, u64_ty, &[voffset]);
            let s = self.b.emit_res(OP_U_CONVERT, u64_ty, &[soff]);
            let i = self.b.const_u64(u64::from(offset));
            let v = self.b.emit_res(OP_I_ADD, u64_ty, &[v, s]);
            let v = self.b.emit_res(OP_I_ADD, u64_ty, &[v, i]);
            let start = match idx_bytes {
                Some(idx_bytes) => self.b.emit_res(OP_I_ADD, u64_ty, &[idx_bytes, v]),
                None => v,
            };
            Some((is_ia, extent, start))
        } else {
            None
        };
        (elem_va, Bounds { gate, limit, checks_offset, check_offset_const, byte_off: check_off, vertex })
    }

    fn within(&mut self, bounds: Bounds, end: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let old = if bounds.checks_offset.is_none() && !bounds.check_offset_const {
            bounds.gate.unwrap_or_else(|| self.b.const_bool(true))
        } else {
            let adj = match bounds.checks_offset {
                Some(checks) => {
                    let zero = self.b.const_u32(0);
                    self.b.select(u32_ty, checks, end, zero)
                }
                None => end,
            };
            let room = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[bounds.limit, adj]);
            let last = self.b.emit_res(OP_I_SUB, u32_ty, &[bounds.limit, adj]);
            let fits = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[bounds.byte_off, last]);
            let off_ok = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[room, fits]);
            match bounds.gate {
                Some(gate) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[gate, off_ok]),
                None => off_ok,
            }
        };
        let Some((is_ia, extent, start)) = bounds.vertex else { return old };
        let u64_ty = self.b.ty_u64();
        let end = self.b.emit_res(OP_U_CONVERT, u64_ty, &[end]);
        let end = self.b.emit_res(OP_I_ADD, u64_ty, &[start, end]);
        let extent = self.b.emit_res(OP_U_CONVERT, u64_ty, &[extent]);
        let fits = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[end, extent]);
        let fits = match bounds.gate {
            Some(gate) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[gate, fits]),
            None => fits,
        };
        self.b.select(bool_ty, is_ia, fits, old)
    }

    fn guard(&mut self, cond: u32, ranges: Option<(Bounds, &[u64])>, k: usize) -> u32 {
        let Some((bounds, ends)) = ranges else {
            return cond;
        };
        let bool_ty = self.b.ty_bool();
        let end = self.b.const_u32(ends[k] as u32);
        let fits = self.within(bounds, end);
        self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[cond, fits])
    }

    /// Evaluates `cond && within(bounds, ends[k])` for every monotonically increasing `ends[k]`
    /// using a single `limit - byte_off` subtraction (and single `extent - start` for vertex buffers).
    /// Every `end` in `ends` must be non-zero so `start > extent` (which clamps vertex room to `0`)
    /// fails every check.
    fn guards(&mut self, cond: u32, bounds: Bounds, ends: &[u64]) -> Vec<u32> {
        debug_assert!(ends.iter().all(|&e| e > 0), "guards requires non-zero end offsets");
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let gated_cond = match bounds.gate {
            Some(gate) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[cond, gate]),
            None => cond,
        };
        let old_avail = if bounds.checks_offset.is_none() && !bounds.check_offset_const {
            None
        } else {
            let in_old = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[bounds.byte_off, bounds.limit]);
            let room_old = self.b.emit_res(OP_I_SUB, u32_ty, &[bounds.limit, bounds.byte_off]);
            let base_old = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[gated_cond, in_old]);
            let avail_old = match bounds.checks_offset {
                Some(checks) => {
                    let max = self.b.const_u32(u32::MAX);
                    self.b.select(u32_ty, checks, room_old, max)
                }
                None => room_old,
            };
            Some((base_old, avail_old))
        };
        let vertex_avail = bounds.vertex.map(|(is_ia, extent, start)| {
            let u64_ty = self.b.ty_u64();
            let zero = self.b.const_u32(0);
            let ext64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[extent]);
            let in_v = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[start, ext64]);
            let room64 = self.b.emit_res(OP_I_SUB, u64_ty, &[ext64, start]);
            let max_end = ends.iter().copied().max().unwrap_or(0);
            let cap64 = self.b.const_u64(max_end);
            let cap32 = self.b.const_u32(max_end as u32);
            let full_room = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[room64, cap64]);
            let room32 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[room64]);
            let clamped32 = self.b.select(u32_ty, full_room, cap32, room32);
            let avail_v = self.b.select(u32_ty, in_v, clamped32, zero);
            (is_ia, avail_v)
        });
        ends.iter()
            .map(|&e| {
                let end = self.b.const_u32(e as u32);
                let old = match old_avail {
                    None => gated_cond,
                    Some((base_old, avail_old)) => {
                        let fits = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[avail_old, end]);
                        self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[base_old, fits])
                    }
                };
                match vertex_avail {
                    None => old,
                    Some((is_ia, avail_v)) => {
                        let fits_v = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[avail_v, end]);
                        let fits_v = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[gated_cond, fits_v]);
                        self.b.select(bool_ty, is_ia, fits_v, old)
                    }
                }
            })
            .collect()
    }

    /// Whether a typed access by index goes to the card's own formatted instruction (`card_host`), and the `V#` it reads; `None` where it never does.
    /// The card gives a missing channel the format's first, and its stores follow DST_SEL: selectors become SEL_0/SEL_1 and X, Y, Z, W (RX 9070 XT).
    fn card_formatted(
        &mut self,
        v: [u32; 4],
        base_va: u32,
        stride: u32,
        static_fmt: Option<u8>,
        by_index: bool,
        is_store: bool,
    ) -> Option<CardFormatted> {
        let formats = self.opts.card_formats[usize::from(is_store)];
        if formats == 0
            || !by_index
            || self.software_only
            || !self.card_host()
            || self.opts.strip_custom_ext_for_validation
            || !self.title_space()
        {
            return None;
        }
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let [w0, w1, num_records, w3] = v;
        let host_of = |f: u32| if formats >> f & 1 != 0 { gfx11_buffer_format(f) } else { 0 };
        let bytes_of = |f: u32| {
            let entry = gfx10_format_entry(f);
            (0..4).map(|channel| entry >> (6 * channel) & 0x3f).sum::<u32>() / 8
        };
        let channels_of = |f: u32| gfx10_format_entry(f) >> 28 & 7;
        let c8 = self.b.const_u32(8);
        let c16 = self.b.const_u32(16);
        let (host_fmt, bytes, channels, mut ok) = match static_fmt {
            Some(f) => {
                let f = u32::from(f);
                let host = host_of(f);
                if host == 0 {
                    return None;
                }
                (self.b.const_u32(host), self.b.const_u32(bytes_of(f)), self.b.const_u32(channels_of(f)), None)
            }
            None => {
                let var = match self.card_fmt_var[usize::from(is_store)] {
                    Some(var) => var,
                    None => {
                        let entries: Vec<u32> =
                            (0..=77).map(|f| self.b.const_u32(host_of(f) | bytes_of(f) << 8 | channels_of(f) << 16)).collect();
                        let arr_ty = self.b.ty_array(u32_ty, 78);
                        let table = self.b.const_composite(arr_ty, &entries);
                        let var = self.b.local_var_init(arr_ty, table);
                        self.card_fmt_var[usize::from(is_store)] = Some(var);
                        var
                    }
                };
                let fmt = self.buffer_format(w3, None);
                let max = self.b.const_u32(77);
                let idx = self.b.glsl(u32_ty, GLSL_U_MIN, &[fmt, max]);
                let ptr_ty = self.b.ty_ptr(SC_FUNCTION, u32_ty);
                let ptr = self.b.access_chain(ptr_ty, var, &[idx]);
                let entry = self.b.load(u32_ty, ptr);
                let host = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[entry, zero, c8]);
                let bytes = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[entry, c8, c8]);
                let channels = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[entry, c16, c8]);
                (host, bytes, channels, Some(self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[host, zero])))
            }
        };
        let mut why = [ok, None, None, None];
        let mut and = |ctx: &mut Self, reason: usize, cond: u32| {
            ok = Some(match ok {
                Some(so_far) => ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[so_far, cond]),
                None => cond,
            });
            why[reason] = Some(match why[reason] {
                Some(so_far) => ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[so_far, cond]),
                None => cond,
            });
        };
        let w3_bits = self.b.const_u32(0x2080_0000);
        let w1_bits = self.b.const_u32(0x8000_0000);
        let in3 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, w3_bits]);
        let in1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, w1_bits]);
        let either = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[in3, in1]);
        let plain = self.b.emit_res(OP_I_EQUAL, bool_ty, &[either, zero]);
        and(self, 1, plain);
        // An RX 9070 XT hangs on a typed load whose element is larger than the stride (measured:
        // 16_UNORM, stride 1, OOB_SELECT 0). The console's GPU finds every such access out of range.
        let fits = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[stride, bytes]);
        and(self, 2, fits);
        if let Some((low, high)) = self.harness.is_some().then(|| self.harness_window()).flatten() {
            let n64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[num_records]);
            let stride64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[stride]);
            let bytes = self.b.emit_res(OP_I_MUL, u64_ty, &[n64, stride64]);
            let element = self.b.const_u64(16);
            let reach = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, bytes]);
            let reach = self.b.emit_res(OP_I_ADD, u64_ty, &[reach, element]);
            let from = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[base_va, low]);
            let to = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[reach, high]);
            and(self, 3, from);
            and(self, 3, to);
        }
        // GFX12's word 1 has SWIZZLE_ENABLE in bits 30-31; word 3 has a 6-bit format at bit 12, a stride scale in 18-19 and compression in 24-27,
        // where the console's has a 7-bit format, RESOURCE_LEVEL and LLC_NOALLOC.
        let keep1 = self.b.const_u32(0x3FFF_FFFF);
        let keep3 = self.b.const_u32(0xF060_0FFF);
        let c12 = self.b.const_u32(12);
        let c6 = self.b.const_u32(6);
        let host_w1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, keep1]);
        let host_w3 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, keep3]);
        let mut host_w3 = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[host_w3, host_fmt, c12, c6]);
        let mut filled = [None; 4];
        if is_store {
            let in_place = self.b.const_u32(4 | 5 << 3 | 6 << 6 | 7 << 9);
            host_w3 = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[host_w3, in_place, zero, c12]);
        } else {
            let (c1, c3, c4, c7) = (self.b.const_u32(1), self.b.const_u32(3), self.b.const_u32(4), self.b.const_u32(7));
            for c in 0..4 {
                let at = self.b.const_u32(3 * c);
                let sel = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, at, c3]);
                let names = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[sel, c4]);
                let channel = self.b.emit_res(OP_I_SUB, u32_ty, &[sel, c4]);
                let lacks = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[channel, channels]);
                let missing = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[names, lacks]);
                let is_w = self.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, c7]);
                let fill = self.b.select(u32_ty, is_w, c1, zero);
                filled[c as usize] = Some(self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[missing, is_w]));
                let sel = self.b.select(u32_ty, missing, fill, sel);
                host_w3 = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[host_w3, sel, at, c3]);
            }
        }
        let uvec4_ty = self.b.ty_uvec4();
        let desc = self.b.composite_construct(uvec4_ty, &[w0, host_w1, num_records, host_w3]);
        ok.map(|ok| (ok, desc, filled, channels, why))
    }

    fn card_check_record(&mut self, ring: u64, differs: u32, record: &mut dyn FnMut(&mut Self) -> [u32; 12]) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let (rec_lbl, rec_end) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(rec_end);
        self.b.branch_cond(differs, rec_lbl, rec_end);
        self.b.label(rec_lbl);
        self.invalidate_cache();
        let at = self.b.const_u64(ring);
        let word = self.title_word(at);
        let scope = self.b.const_u32(SCOPE_DEVICE);
        let order = self.b.const_u32(MEM_SEM_NONE);
        let one = self.b.const_u32(1);
        let slot = self.b.emit_res(OP_ATOMIC_I_ADD, u32_ty, &[word, scope, order, one]);
        let kept = self.b.const_u32(CARD_CHECK_KEPT as u32);
        let room = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[slot, kept]);
        let (keep_lbl, keep_end) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(keep_end);
        self.b.branch_cond(room, keep_lbl, keep_end);
        self.b.label(keep_lbl);
        self.invalidate_cache();
        let slot64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[slot]);
        let size = self.b.const_u64(CARD_CHECK_RECORD);
        let first = self.b.const_u64(ring + CARD_CHECK_HEAD);
        let off = self.b.emit_res(OP_I_MUL, u64_ty, &[slot64, size]);
        let at = self.b.emit_res(OP_I_ADD, u64_ty, &[first, off]);
        for (k, value) in record(self).into_iter().enumerate() {
            let step = self.b.const_u64(4 * k as u64);
            let to = self.b.emit_res(OP_I_ADD, u64_ty, &[at, step]);
            let to = self.title_word(to);
            self.b.store_aligned(to, value, 4);
        }
        self.b.branch(keep_end);
        self.b.label(keep_end);
        self.invalidate_cache();
        self.b.branch(rec_end);
        self.b.label(rec_end);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn checked_buffer(
        &mut self,
        inst: &Instruction,
        name: &str,
        [data, addr, rsrc, soffset]: [Option<Operand>; 4],
        offset: u16,
        offen: bool,
        idxen: bool,
        format: Option<u8>,
        ring: u64,
        access: Checked,
    ) -> Result<(), SpirvError> {
        let (Some(addr), Some(rsrc), Some(soffset)) = (addr, rsrc, soffset) else {
            return Ok(());
        };
        let Checked { v, base_va, stride, at: [vindex, voffset, soff], soff_is_zero, data_reg, dwords, rsrc_code, known } = access;
        let [_, _, num_records, w3] = v;
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let is_store = name.contains("_store_");
        let formatted = name.contains("_format_") || format.is_some();
        let is_d16 = formatted && name.contains("_d16_");
        let kind = 1 + 3 * u32::from(is_store) + u32::from(formatted) + u32::from(is_d16);
        let count = if formatted { format_comp_count(name) } else { mem_dword_count(name, dwords) as usize };
        let regs = if is_d16 { count.div_ceil(2) } else { count };
        let takes = self.opts.card_check_takes;
        let software = |ctx: &mut Self| {
            ctx.software_only = true;
            let lowered = ctx.lower_buffer_access(inst, name, data, addr, rsrc, soffset, offset, offen, idxen, format, false);
            ctx.software_only = false;
            lowered
        };
        let card = |ctx: &mut Self| ctx.native_buffer(name, data_reg, dwords, v, base_va, stride, [vindex, voffset, soff], soff_is_zero, offset, offen, idxen, format, rsrc_code, known);
        let active = self.exec_active();
        let (own, full) = if is_store {
            let (elem_va, bounds) = self.buffer_bounds(name, [num_records, w3], base_va, stride, [vindex, voffset, soff], offset, idxen, false, rsrc_code, KnownModes::default());
            let bytes = if formatted { self.formatted_byte_count(w3, format) } else { self.b.const_u32(4 * count as u32) };
            let whole = self.within(bounds, bytes);
            let seen = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[active, whole]);
            if takes {
                software(self)?;
                let full = self.element_words(elem_va, bytes, seen);
                card(self);
                (self.element_words(elem_va, bytes, seen), full)
            } else {
                card(self);
                let own = self.element_words(elem_va, bytes, seen);
                software(self)?;
                (own, self.element_words(elem_va, bytes, seen))
            }
        } else {
            let reg = |r: usize| data_reg.saturating_add(r as u8);
            let held: Vec<u32> = (0..regs).map(|r| self.read_vgpr(reg(r))).collect();
            software(self)?;
            let full: Vec<u32> = (0..regs).map(|r| self.read_vgpr(reg(r))).collect();
            for (r, &value) in held.iter().enumerate() {
                self.write_vgpr(reg(r), value);
            }
            card(self);
            let own: Vec<u32> = (0..regs).map(|r| self.read_vgpr(reg(r))).collect();
            if !takes {
                for (r, &value) in full.iter().enumerate() {
                    self.write_vgpr(reg(r), value);
                }
            }
            (own, full)
        };
        let inst_off = self.b.const_u32(u32::from(offset));
        let place = self.b.emit_res(OP_I_ADD, u32_ty, &[voffset, inst_off]);
        let place = self.b.emit_res(OP_I_ADD, u32_ty, &[place, soff]);
        self.card_check_differ(ring, &own, &full, active, [inst.offset as u32, vindex, place, kind], v);
        Ok(())
    }

    fn element_words(&mut self, at: u32, bytes: u32, seen: u32) -> Vec<u32> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let low = self.b.emit_res(OP_U_CONVERT, u32_ty, &[at]);
        let c3 = self.b.const_u32(3);
        let lead = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[low, c3]);
        let end = self.b.emit_res(OP_I_ADD, u32_ty, &[lead, bytes]);
        let aligned = self.b.const_u64(!3);
        let first = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[at, aligned]);
        let vars: Vec<u32> = (0..5)
            .map(|_| {
                let var = self.b.local_var(u32_ty);
                self.b.store(var, zero);
                var
            })
            .collect();
        let (read_lbl, read_end) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(read_end);
        self.b.branch_cond(seen, read_lbl, read_end);
        self.b.label(read_lbl);
        self.invalidate_cache();
        let one = self.b.const_u64(1);
        let c8 = self.b.const_u32(8);
        for (k, &var) in vars.iter().enumerate() {
            let from = self.b.const_u32(4 * k as u32);
            let to = self.b.const_u32(4 * k as u32 + 4);
            let reached = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[from, end]);
            let (word_lbl, word_end) = (self.b.alloc_id(), self.b.alloc_id());
            self.b.selection_merge(word_end);
            self.b.branch_cond(reached, word_lbl, word_end);
            self.b.label(word_lbl);
            self.invalidate_cache();
            let step = self.b.const_u64(4 * k as u64);
            let word_at = self.b.emit_res(OP_I_ADD, u64_ty, &[first, step]);
            let word = self.phys_load_u32(word_at);
            let below = |ctx: &mut Self, edge: u32| {
                let bits = ctx.b.emit_res(OP_I_MUL, u32_ty, &[edge, c8]);
                let shifted = ctx.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[one, bits]);
                ctx.b.emit_res(OP_I_SUB, u64_ty, &[shifted, one])
            };
            let start = self.b.glsl(u32_ty, GLSL_U_MAX, &[lead, from]);
            let start = self.b.emit_res(OP_I_SUB, u32_ty, &[start, from]);
            let stop = self.b.glsl(u32_ty, GLSL_U_MIN, &[end, to]);
            let stop = self.b.emit_res(OP_I_SUB, u32_ty, &[stop, from]);
            let upto = below(self, stop);
            let before = below(self, start);
            let mask = self.b.emit_res(OP_BITWISE_XOR, u64_ty, &[upto, before]);
            let mask = self.b.emit_res(OP_U_CONVERT, u32_ty, &[mask]);
            let kept = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[word, mask]);
            self.b.store(var, kept);
            self.b.branch(word_end);
            self.b.label(word_end);
            self.invalidate_cache();
        }
        self.b.branch(read_end);
        self.b.label(read_end);
        self.invalidate_cache();
        vars.into_iter().map(|var| self.b.load(u32_ty, var)).collect()
    }

    pub(super) fn card_check_differ(&mut self, ring: u64, own: &[u32], full: &[u32], gate: u32, [code_at, index, place, kind]: [u32; 4], v: [u32; 4]) {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let mut differs = self.b.const_bool(false);
        let (mut which, mut mask, mut card, mut translation) = (zero, zero, zero, zero);
        for k in (0..own.len()).rev() {
            let ne = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[own[k], full[k]]);
            differs = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[differs, ne]);
            let bit = self.b.const_u32(1 << k);
            let bit = self.b.select(u32_ty, ne, bit, zero);
            mask = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[mask, bit]);
            let at = self.b.const_u32(k as u32);
            which = self.b.select(u32_ty, ne, at, which);
            card = self.b.select(u32_ty, ne, own[k], card);
            translation = self.b.select(u32_ty, ne, full[k], translation);
        }
        let differs = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[differs, gate]);
        let [w0, w1, num_records, w3] = v;
        let c8 = self.b.const_u32(8);
        let kind = self.b.const_u32(kind);
        let tag = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[which, c8]);
        let tag = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[tag, kind]);
        let code_at = self.b.const_u32(code_at);
        let program = self.b.const_u32(self.opts.card_check_program);
        self.card_check_record(ring, differs, &mut |_| [code_at, index, card, translation, w0, w1, num_records, w3, place, mask, program, tag]);
    }

    fn card_host(&self) -> bool {
        match self.opts.target.gfx {
            HostGfx::Gfx12 => true,
            HostGfx::Gfx11 => self.opts.target.gfx11_native_buffers,
            HostGfx::Gfx10_3 => false,
        }
    }

    fn compact_indexed_buffers(&self) -> bool {
        self.opts.target.gfx == HostGfx::Gfx12 && matches!(self.opts.stage, ShaderStage::Compute | ShaderStage::Mesh)
    }

    pub(super) fn native_buffers(&self) -> bool {
        (matches!(self.opts.target.gfx, HostGfx::Gfx10_3 | HostGfx::Gfx12)
            || (self.opts.target.gfx == HostGfx::Gfx11 && self.opts.target.gfx11_native_buffers))
            && !self.opts.full_buffers
            && !self.software_only
            && !self.opts.strip_custom_ext_for_validation
            && self.title_space()
            && self.title_addresses_are_the_cards()
    }

    #[allow(clippy::too_many_arguments)]
    fn native_buffer(
        &mut self,
        name: &str,
        data_reg: u8,
        dwords: u8,
        v: [u32; 4],
        base_va: u32,
        stride: u32,
        [vindex, voffset, soff]: [u32; 3],
        soff_is_zero: bool,
        offset: u16,
        offen: bool,
        idxen: bool,
        format: Option<u8>,
        rsrc: u8,
        known: KnownModes,
    ) {
        let zero = self.b.const_u32(0);
        let is_store = name.contains("_store_");
        let formatted = name.contains("_format_") || format.is_some();
        let is_d16 = name.contains("_d16_");
        // `_d16_hi`: the one half is the register's high half, the low half stays (RDNA2).
        let d16_hi = name.contains("_d16_hi");
        let voff = if offen { voffset } else { zero };
        let mut flags = RAW_DESC_DIM_BUFFER;
        if self.coherent {
            flags |= RAW_DESC_FLAG_COHERENT;
        }
        if formatted {
            flags |= RAW_DESC_FLAG_FORMAT;
        }
        let count = if formatted { format_comp_count(name) } else { mem_dword_count(name, dwords) as usize };
        let d16 = formatted && is_d16;
        // The card's typed store copies data into channels the instruction does not name (the console writes 0) and takes a two-channel format's Y from the fourth value:
        // every typed store gives the card four values, 0 past the instruction's, and Y again as the fourth for a two-channel format (RX 9070 XT).
        let given = if formatted && is_store { 4 } else { count };
        if d16 {
            flags |= RAW_DESC_FLAG_D16 | (given as u32 - 1) << RAW_DESC_D16_HALVES;
        }
        let regs = if d16 { count.div_ceil(2) } else { count };
        if !formatted {
            let ignores_index = known.ignores_index();
            let desc = self.native_raw_vsharp(v, !idxen && !ignores_index, known);
            let index = if idxen && !ignores_index {
                self.with_lane_known(v[3], vindex, false, known.add_tid)
            } else {
                zero
            };
            if is_store {
                let vals: Vec<u32> = (0..regs).map(|r| self.read_vgpr(data_reg.saturating_add(r as u8))).collect();
                let active = self.exec_active();
                let (store_lbl, stored_lbl) = (self.b.alloc_id(), self.b.alloc_id());
                self.b.selection_merge(stored_lbl);
                self.b.branch_cond(active, store_lbl, stored_lbl);
                self.b.label(store_lbl);
                for first in (0..regs).step_by(4) {
                    let n = (regs - first).min(4);
                    self.native_store(flags, desc, [voff, soff, index], u32::from(offset) + 4 * first as u32, &vals[first..first + n]);
                }
                self.b.branch(stored_lbl);
                self.b.label(stored_lbl);
                self.invalidate_cache();
                return;
            }
            let mut loaded = Vec::with_capacity(regs);
            for first in (0..regs).step_by(4) {
                let n = (regs - first).min(4);
                loaded.extend(self.native_load(flags, desc, [voff, soff, index], u32::from(offset) + 4 * first as u32, n));
            }
            if idxen && self.vertex_extents() {
                self.cut_at_vertex_extent(rsrc, v, [index, voff, soff], offset, format, (count, false, false, zero, zero), known, &mut loaded);
            }
            for (r, value) in loaded.into_iter().enumerate() {
                self.write_vgpr(data_reg.saturating_add(r as u8), value);
            }
            return;
        }

        // Typed buffer accesses hang with `stride > 0` and `offset + element_size > stride`, or an address that violates the format's alignment (RX 9070 XT, Mesa `ac_shader_util.c:516`):
        // they go through an unstrided raw `V#` gated by `console_in_range`, the offset range and `align_ok`; unaligned sites split per channel behind a wave-uniform guard.
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();
        let ignores_index = known.ignores_index();
        let known_format = format.or(known.format);
        let typed = if known_format.is_none() && !is_store && !d16 && (2..=4).contains(&count)
            && let Some(typed) = self.reuse_guarded_format(rsrc, v[3], count)
        {
            typed
        } else {
            self.native_typed_vsharp(v[3], known_format, is_store, count)
        };
        let zero_offset = !offen && offset == 0 && soff_is_zero;
        let needs_index = !ignores_index;
        let console_index = if needs_index {
            self.with_lane_known(v[3], if idxen { vindex } else { zero }, !idxen, known.add_tid)
        } else {
            zero
        };
        let local = if offset == 0 {
            voff
        } else {
            let inst_off = self.b.const_u32(u32::from(offset));
            self.b.emit_res(OP_I_ADD, u32_ty, &[voff, inst_off])
        };
        let whole = if soff_is_zero {
            local
        } else {
            self.b.emit_res(OP_I_ADD, u32_ty, &[local, soff])
        };
        let (desc, call_at, call_off, in_bounds, unaligned_ctx) = {
            let compact_span = self.opts.stage == ShaderStage::Mesh && offen && soff_is_zero;
            let vertex = compact_span
                && known.compact_vertex
                && offset <= 0xfff
                && known.oob_select == Some(3)
                && known.add_tid == Some(false)
                && !idxen
                && !is_store
                && !d16
                && offset & 3 == 0
                && self.exec_all
                && self.lane_gate.is_none()
                && !self.w64.active()
                && format.is_some_and(|f| {
                    let f = u32::from(f);
                    gfx11_buffer_format(f) != 0 && (gfx10_format_entry(f) >> 28 & 7) != 0
                });
            let window = if !self.guarded_formats.is_empty()
                && idxen
                && zero_offset
                && !is_store
                && !d16
                && known.stride.is_none()
                && known.oob_select.is_none()
                && known_format.is_none()
                && !(known.aligned_base && known.aligned_stride)
            {
                self.mesh_index_window(v, stride, &typed, RAW_RECORDS)
            } else {
                None
            };
            let lane_in = if vertex || window.is_some() {
                self.b.const_bool(true)
            } else if (self.compact_indexed_buffers() || self.opts.stage == ShaderStage::Compute && !is_store)
                && (idxen && zero_offset || compact_span)
                && known.oob_select.is_none()
            {
                self.indexed_record_in_range(v, stride, console_index, compact_span.then_some(local), &typed)
            } else {
                let inside = self.console_in_range([stride, v[2], v[3]], [console_index, local, whole], zero_offset, typed.last_byte, known.oob_select);
                let valid = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[typed.none]);
                self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[inside, valid])
            };

            let mask16 = self.b.const_u32(0xFFFF);
            let (adj_w0, adj_w1, whole_rem) = if !offen && (offset != 0 || !soff_is_zero) {
                let whole64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[whole]);
                let adj_va = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, whole64]);
                let c32_64 = self.b.const_u64(32);
                let adj_w0 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[adj_va]);
                let adj_hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[adj_va, c32_64]);
                let adj_hi = self.b.emit_res(OP_U_CONVERT, u32_ty, &[adj_hi]);
                let adj_w1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[adj_hi, mask16]);
                (adj_w0, adj_w1, zero)
            } else {
                let adj_w1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[v[1], mask16]);
                (v[0], adj_w1, whole)
            };

            let c15 = self.b.const_u32(15);
            let not15 = self.b.const_u32(!15u32);
            let base_rem = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[adj_w0, c15]);
            let aligned_w0 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[adj_w0, not15]);

            const RAW_RECORDS: u32 = 0x7FFF_FFF0;
            let no_index = known.stride == Some(0) || (!idxen && known.add_tid == Some(false));
            let fold_alignment = (self.opts.stage == ShaderStage::Compute || self.compact_indexed_buffers())
                && zero_offset
                && idxen
                && !no_index
                && known_format.is_none()
                && !(known.aligned_base && known.aligned_stride);
            let (disp32, in_range_32) = if vertex {
                (self.b.emit_res(OP_I_ADD, u32_ty, &[base_rem, local]), lane_in)
            } else if let Some(window) = window {
                let inside = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[console_index, window.last_index]);
                let indexed = self.b.emit_res(OP_I_MUL, u32_ty, &[console_index, stride]);
                let disp = self.b.emit_res(OP_I_ADD, u32_ty, &[indexed, base_rem]);
                let misaligned = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[disp, typed.align_mask]);
                let offset = self.pack_u64(indexed, misaligned);
                let fits = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[offset, window.byte_end]);
                (disp, self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[inside, fits]))
            } else if no_index && !offen {
                (base_rem, lane_in)
            } else {
                let limit = self.b.const_u32(RAW_RECORDS);
                let max_off = self.b.emit_res(OP_I_SUB, u32_ty, &[limit, typed.bytes]);
                let idx_bytes = if no_index {
                    self.b.const_u64(0)
                } else {
                    let idx64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[console_index]);
                    let stride64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[stride]);
                    self.b.emit_res(OP_I_MUL, u64_ty, &[idx64, stride64])
                };
                let indexed = self.b.emit_res(OP_U_CONVERT, u32_ty, &[idx_bytes]);
                let start = self.b.emit_res(OP_I_ADD, u32_ty, &[indexed, base_rem]);
                let disp = self.b.emit_res(OP_I_ADD, u32_ty, &[start, whole_rem]);
                let fits = if no_index || !idxen {
                    let last = self.b.emit_res(OP_I_SUB, u32_ty, &[max_off, start]);
                    self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[whole_rem, last])
                } else {
                    let last = self.b.emit_res(OP_I_SUB, u32_ty, &[max_off, base_rem]);
                    let last = self.b.emit_res(OP_U_CONVERT, u64_ty, &[last]);
                    let at = if fold_alignment {
                        let misaligned = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[disp, typed.align_mask]);
                        let reject = self.pack_u64(zero, misaligned);
                        self.b.emit_res(OP_BITWISE_OR, u64_ty, &[idx_bytes, reject])
                    } else if offen {
                        let whole64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[whole_rem]);
                        self.b.emit_res(OP_I_ADD, u64_ty, &[idx_bytes, whole64])
                    } else {
                        idx_bytes
                    };
                    self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[at, last])
                };
                (disp, self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[lane_in, fits]))
            };
            let raw_records = self.b.const_u32(RAW_RECORDS);
            let may_unalign_offset = offen
                || !soff_is_zero
                || match typed.static_align_mask {
                    Some(0) => false,
                    Some(mask) => (u32::from(offset) & mask) != 0,
                    None => (offset & 3) != 0,
                };
            let aligned = known.aligned_base && (no_index || known.aligned_stride) && !may_unalign_offset;
            let (fits, unaligned_ctx) = if aligned || fold_alignment || typed.static_align_mask == Some(0) {
                (in_range_32, None)
            } else {
                let check = if vertex { base_rem } else { disp32 };
                let rem = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[check, typed.align_mask]);
                let align_ok = self.b.emit_res(OP_I_EQUAL, bool_ty, &[rem, zero]);
                let fits = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[in_range_32, align_ok]);
                let uctx = if may_unalign_offset {
                    let not_align = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[align_ok]);
                    let unaligned = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[in_range_32, not_align]);
                    Some(NativeUnaligned { aligned_w0, adj_w1, raw_records, disp32, unaligned })
                } else {
                    None
                };
                (fits, uctx)
            };
            let oob_voff = self.b.const_u32(0x8000_0000);
            let hw_voff = self.b.select(u32_ty, fits, disp32, oob_voff);

            let raw_desc = self.b.composite_construct(uvec4_ty, &[aligned_w0, adj_w1, raw_records, typed.raw_w3]);
            (raw_desc, [hw_voff, zero, zero], 0, fits, unaligned_ctx)
        };

        if is_store {
            let vals: Vec<u32> = (0..regs).map(|r| self.read_vgpr(data_reg.saturating_add(r as u8))).collect();
            let (c2, c16) = (self.b.const_u32(2), self.b.const_u32(16));
            let mut four: Vec<u32> = (0..4)
                .map(|c| match (c < count, d16) {
                    (false, _) => zero,
                    (true, false) => vals[c],
                    (true, true) => {
                        let at = self.b.const_u32(if c % 2 == 1 || d16_hi { 16 } else { 0 });
                        self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[vals[c / 2], at, c16])
                    }
                })
                .collect();
            let raw_four: [u32; 4] = [four[0], four[1], four[2], four[3]];
            let two = self.b.emit_res(OP_I_EQUAL, bool_ty, &[typed.channels, c2]);
            four[3] = self.b.select(u32_ty, two, four[1], four[3]);
            let vals = if d16 {
                (0..2).map(|r| self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[four[2 * r], four[2 * r + 1], c16, c16])).collect()
            } else {
                four
            };
            let active = self.exec_active();
            let (store_lbl, stored_lbl) = (self.b.alloc_id(), self.b.alloc_id());
            self.b.selection_merge(stored_lbl);
            self.b.branch_cond(active, store_lbl, stored_lbl);
            self.b.label(store_lbl);
            self.native_store(flags, desc, call_at, call_off, &vals);
            self.b.branch(stored_lbl);
            self.b.label(stored_lbl);
            self.invalidate_cache();
            if let Some(uctx) = unaligned_ctx {
                let uactive = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[uctx.unaligned, active]);
                let uctx = NativeUnaligned { unaligned: uactive, ..uctx };
                self.native_unaligned_typed_store(flags, count, d16, format, &typed, uctx, raw_four);
            }
            return;
        }
        let mut loaded = self.native_load(flags, desc, call_at, call_off, regs);
        if let Some(filled_mask) = typed.filled_mask {
            let outside = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[in_bounds]);
            for c in 0..count {
                let bit_c = self.b.const_u32(1u32 << (3 * c));
                let hit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[filled_mask, bit_c]);
                let filled = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[hit, zero]);
                let clear = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[filled, outside]);
                let (r, cleared) = if d16 {
                    let (at, c16) = (self.b.const_u32(16 * (c as u32 % 2)), self.b.const_u32(16));
                    (c / 2, self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[loaded[c / 2], zero, at, c16]))
                } else {
                    (c, zero)
                };
                loaded[r] = self.b.select(u32_ty, clear, cleared, loaded[r]);
            }
        }
        if let Some(uctx) = unaligned_ctx {
            self.native_unaligned_typed_load(count, d16, format, &typed, uctx, &mut loaded);
        }
        if idxen && self.vertex_extents() {
            let shape = (count, true, d16, typed.channels, typed.bytes);
            self.cut_at_vertex_extent(rsrc, v, [console_index, voff, soff], offset, format, shape, known, &mut loaded);
        }
        for (r, value) in loaded.into_iter().enumerate() {
            let reg = data_reg.saturating_add(r as u8);
            // An odd last half leaves the register's high half as it was (measured on RDNA2).
            let value = if d16 && d16_hi {
                let (held, c16) = (self.read_vgpr(reg), self.b.const_u32(16));
                self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[held, value, c16, c16])
            } else if d16 && count % 2 == 1 && r == regs - 1 {
                let (held, c16) = (self.read_vgpr(reg), self.b.const_u32(16));
                self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[held, value, zero, c16])
            } else {
                value
            };
            self.write_vgpr(reg, value);
        }
    }

    fn vertex_extents(&self) -> bool {
        self.opts.vertex_buffer_extents.0 && self.opts.stage == ShaderStage::Vertex && self.harness.is_none()
    }

    #[allow(clippy::too_many_arguments)]
    fn cut_at_vertex_extent(
        &mut self,
        rsrc: u8,
        [_, w1, _, w3]: [u32; 4],
        [index, voff, soff]: [u32; 3],
        offset: u16,
        format: Option<u8>,
        (count, formatted, d16, channels, bytes): (usize, bool, bool, u32, u32),
        known: KnownModes,
        loaded: &mut [u32],
    ) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let (is_ia, extent) = self.vertex_buffer_extent(rsrc);
        let (c14, c16) = (self.b.const_u32(14), self.b.const_u32(16));
        let wide = |ctx: &mut Self, x: u32| ctx.b.emit_res(OP_U_CONVERT, u64_ty, &[x]);
        let (voff, soff, extent) = (wide(self, voff), wide(self, soff), wide(self, extent));
        let at = if known.stride == Some(0) {
            self.b.emit_res(OP_I_ADD, u64_ty, &[voff, soff])
        } else {
            let index = wide(self, index);
            let stride = match known.stride {
                Some(s) => self.b.const_u64(u64::from(s)),
                None => {
                    let s = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w1, c16, c14]);
                    wide(self, s)
                }
            };
            let at = self.b.emit_res(OP_I_MUL, u64_ty, &[index, stride]);
            let at = self.b.emit_res(OP_I_ADD, u64_ty, &[at, voff]);
            self.b.emit_res(OP_I_ADD, u64_ty, &[at, soff])
        };
        let inst_off = self.b.const_u64(u64::from(offset));
        let start = self.b.emit_res(OP_I_ADD, u64_ty, &[at, inst_off]);
        let past = |ctx: &mut Self, end: u32| {
            let end = wide(ctx, end);
            let end = ctx.b.emit_res(OP_I_ADD, u64_ty, &[start, end]);
            let over = ctx.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[end, extent]);
            ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_ia, over])
        };
        if !formatted {
            for (r, value) in loaded.iter_mut().enumerate() {
                let end = self.b.const_u32(4 * (r as u32 + 1));
                let cut = past(self, end);
                *value = self.b.select(u32_ty, cut, zero, *value);
            }
            return;
        }
        let known = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[channels, zero]);
        let cut = past(self, bytes);
        let cut = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[cut, known]);
        let fmt = self.buffer_format(w3, format);
        let (is_int, _) = self.d16_ints(fmt);
        let one_int = self.b.const_u32(1);
        let one_float = self.b.const_u32(1.0_f32.to_bits());
        let one = self.b.select(u32_ty, is_int, one_int, one_float);
        let nfmt = d16.then(|| {
            let entry = self.format_entry(fmt);
            self.entry_field(entry, 24, 3)
        });
        for c in 0..count {
            let selector = self.entry_field(w3, 3 * c as u32, 3);
            let explicit_one = self.b.emit_res(OP_I_EQUAL, bool_ty, &[selector, one_int]);
            let value = self.b.select(u32_ty, explicit_one, one, zero);
            let (r, value) = match nfmt {
                Some(nfmt) => {
                    let half = self.d16_load_half(value, nfmt);
                    let at = self.b.const_u32(16 * (c as u32 % 2));
                    (c / 2, self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[loaded[c / 2], half, at, c16]))
                }
                None => (c, value),
            };
            loaded[r] = self.b.select(u32_ty, cut, value, loaded[r]);
        }
    }

    fn with_lane_known(&mut self, w3: u32, index: u32, index_is_zero: bool, add_tid: Option<bool>) -> u32 {
        match add_tid {
            Some(false) => index,
            Some(true) => {
                let lane = self.subgroup_local_id();
                if index_is_zero {
                    lane
                } else {
                    let u32_ty = self.b.ty_u32();
                    self.b.emit_res(OP_I_ADD, u32_ty, &[index, lane])
                }
            }
            None => {
                let u32_ty = self.b.ty_u32();
                let (c1, c23) = (self.b.const_u32(1), self.b.const_u32(23));
                let add_tid = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, c23, c1]);
                let lane = self.subgroup_local_id();
                let tid = self.b.emit_res(OP_I_MUL, u32_ty, &[lane, add_tid]);
                if index_is_zero {
                    tid
                } else {
                    self.b.emit_res(OP_I_ADD, u32_ty, &[index, tid])
                }
            }
        }
    }

    fn mesh_index_window(
        &mut self,
        descriptor: [u32; 4],
        stride: u32,
        typed: &TypedVSharp,
        raw_records: u32,
    ) -> Option<MeshIndexWindow> {
        let plan = self.guarded_formats.last()?;
        if plan.uses.len() < 4
            || self.last_block != Some(plan.next)
            || !plan.uses.contains(&(self.at as usize))
            || plan.value?.bytes != typed.bytes
        {
            return None;
        }
        let label = self.b.current_label();
        if let Some(window) = plan.window
            && window.label == label
            && window.descriptor == descriptor
        {
            return Some(window);
        }
        let [base, _, records, _] = descriptor;
        let [unindexed, enabled] = self.indexed_constraints(descriptor, stride, None, typed);
        let ty = self.b.ty_u32();
        let wide = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let all = self.b.const_u32(u32::MAX);
        let msb = self.b.glsl(ty, GLSL_FIND_U_MSB, &[stride]);
        let bits = self.b.emit_res(OP_I_ADD, ty, &[msb, one]);
        let no_wrap = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, ty, &[all, bits]);
        let last = self.b.emit_res(OP_I_SUB, ty, &[records, one]);
        let limit = self.b.select(ty, unindexed, all, last);
        let last_index = self.b.glsl(ty, GLSL_U_MIN, &[no_wrap, limit]);
        let some = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[records, zero]);
        let count_ok = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[unindexed, some]);
        let valid = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[enabled, count_ok]);
        let end = self.b.const_u32(raw_records + 1);
        let bias = self.entry_field(base, 0, 4);
        let end = self.b.emit_res(OP_I_SUB, ty, &[end, typed.bytes]);
        let end = self.b.emit_res(OP_I_SUB, ty, &[end, bias]);
        let end = self.b.select(ty, valid, end, zero);
        let byte_end = self.b.emit_res(OP_U_CONVERT, wide, &[end]);
        let window = MeshIndexWindow { label, descriptor, last_index, byte_end };
        self.guarded_formats.last_mut()?.window = Some(window);
        Some(window)
    }

    fn indexed_constraints(&mut self, [_, _, records, w3]: [u32; 4], stride: u32, at: Option<u32>, typed: &TypedVSharp) -> [u32; 2] {
        let ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let two = self.b.const_u32(2);
        let mode = self.entry_field(w3, 28, 2);
        let check_stride = self.b.emit_res(OP_I_EQUAL, bool_ty, &[mode, zero]);
        let capacity = self.b.select(ty, check_stride, stride, records);
        let from_one = self.b.emit_res(OP_I_SUB, ty, &[mode, one]);
        let count_only = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[from_one, two]);
        let required = self.b.select(ty, count_only, one, typed.bytes);
        let enough = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[required, capacity]);
        let fits = if let Some(at) = at {
            let last = self.b.emit_res(OP_I_SUB, ty, &[capacity, typed.bytes]);
            let inside = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[at, last]);
            let accepted = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[count_only, inside]);
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[enough, accepted])
        } else {
            enough
        };
        let valid = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[typed.none]);
        let enabled = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[fits, valid]);
        let unindexed = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[mode, two]);
        [unindexed, enabled]
    }

    fn indexed_record_in_range(&mut self, v: [u32; 4], stride: u32, index: u32, at: Option<u32>, typed: &TypedVSharp) -> u32 {
        let [unindexed, enabled] = self.indexed_constraints(v, stride, at, typed);
        let records = v[2];
        let bool_ty = self.b.ty_bool();
        if self.opts.target.gfx != HostGfx::Gfx12 {
            let ty = self.b.ty_u32();
            let zero = self.b.const_u32(0);
            let record = self.b.select(ty, unindexed, zero, index);
            let limit = self.b.select(ty, enabled, records, zero);
            return self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[record, limit]);
        }
        let in_records = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[index, records]);
        let index_ok = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[unindexed, in_records]);
        self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[index_ok, enabled])
    }

    fn console_in_range(
        &mut self,
        [stride, num_records, w3]: [u32; 3],
        [index, local, whole]: [u32; 3],
        zero_offset: bool,
        last_byte: u32,
        mode: Option<u32>,
    ) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let fits = |ctx: &mut Self, at: u32, tail: u32, limit: u32| {
            if zero_offset {
                return ctx.b.emit_res(OP_U_LESS_THAN, bool_ty, &[tail, limit]);
            }
            let high = ctx.b.glsl(u32_ty, GLSL_U_MAX, &[tail, limit]);
            let room = ctx.b.emit_res(OP_I_SUB, u32_ty, &[high, tail]);
            ctx.b.emit_res(OP_U_LESS_THAN, bool_ty, &[at, room])
        };
        if mode == Some(3) {
            return fits(self, whole, last_byte, num_records);
        }
        if mode == Some(2) {
            return self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[num_records, zero]);
        }
        let idx = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[index, num_records]);
        if mode == Some(1) {
            return idx;
        }
        if mode == Some(0) {
            let offset_ok = fits(self, local, last_byte, stride);
            return self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[idx, offset_ok]);
        }
        let mode = self.entry_field(w3, 28, 2);
        let c2 = self.b.const_u32(2);
        let no_index = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[mode, c2]);
        let idx_ok = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[no_index, idx]);
        let structured = self.b.emit_res(OP_I_EQUAL, bool_ty, &[mode, zero]);
        let limit = self.b.select(u32_ty, structured, stride, num_records);
        let from_one = self.b.emit_res(OP_I_SUB, u32_ty, &[mode, one]);
        let records_only = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[from_one, one]);
        let tail = self.b.select(u32_ty, records_only, zero, last_byte);
        let at = if zero_offset {
            zero
        } else {
            let offset = if local == whole { local } else { self.b.select(u32_ty, structured, local, whole) };
            self.b.select(u32_ty, records_only, zero, offset)
        };
        let offset_ok = fits(self, at, tail, limit);
        self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[idx_ok, offset_ok])
    }

    pub(super) fn native_raw_vsharp(&mut self, [w0, w1, num_records, w3]: [u32; 4], card_tid: bool, known: KnownModes) -> u32 {
        let u32_ty = self.b.ty_u32();
        let host_w1 = if known.swizzle_zero {
            w1
        } else {
            let keep1 = self.b.const_u32(0x3FFF_FFFF);
            self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, keep1])
        };
        // RESOURCE_LEVEL (bit 24) on GFX10.3, as the driver sets it in every buffer V# of its own.
        let level = if self.opts.target.gfx == HostGfx::Gfx10_3 { 1 << 24 } else { 0 };
        let raw_bits = 4 | 5 << 3 | 6 << 6 | 7 << 9 | 22 << 12 | level;
        let host_w3 = match (known.oob_select, card_tid, known.add_tid) {
            (Some(oob), false, _) => self.b.const_u32((oob << 28) | raw_bits),
            (Some(oob), true, Some(tid)) => self.b.const_u32((oob << 28) | (u32::from(tid) << 23) | raw_bits),
            (Some(oob), true, None) => {
                let m = self.b.const_u32(0x0080_0000);
                let tid = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, m]);
                let c = self.b.const_u32((oob << 28) | raw_bits);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[tid, c])
            }
            (None, true, Some(tid)) => {
                let m = self.b.const_u32(0x3000_0000);
                let oob = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, m]);
                let c = self.b.const_u32((u32::from(tid) << 23) | raw_bits);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[oob, c])
            }
            _ => {
                let oob = self.b.const_u32(if card_tid { 0x3080_0000 } else { 0x3000_0000 });
                let host_w3 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, oob]);
                let raw = self.b.const_u32(raw_bits);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[host_w3, raw])
            }
        };
        let uvec4_ty = self.b.ty_uvec4();
        self.b.composite_construct(uvec4_ty, &[w0, host_w1, num_records, host_w3])
    }

    pub(super) fn guarded_format(
        &self,
        head: usize,
        body: &super::cfg::Region,
    ) -> Option<GuardedFormat> {
        use super::cfg::{Region, Terminator};
        use crate::gfx10::Fields;
        if self.opts.stage != ShaderStage::Mesh
            || self.opts.target.gfx != HostGfx::Gfx12
            || !self.wave64
            || !self.opts.target.native_lanes()
            || !self.native_buffers()
            || self.harness.is_some()
            || self.opts.probe.is_some()
            || self.w64.active()
            || self.rq.is_active()
            || self.opts.target.nvidia_shapes
            || self.quads
            || self.cfg.uses_dynamic_vgprs
            || !self.loops.is_empty()
            || self.cfg.max_sgpr > 88
            || self.cfg.max_vgpr > 48
            || self.opts.card_check.is_some()
            || self.opts.card_range.is_some()
        {
            return None;
        }
        let first = match body {
            Region::Seq(items) => items.first()?,
            r => r,
        };
        let (Region::Block(next) | Region::If { header: next, .. }) = first else {
            return None;
        };
        let next = *next;
        if !matches!(self.cfg.blocks[head].term, Terminator::Branch {
            cond_op: "s_cbranch_execz", taken, not_taken
        } if not_taken == next && taken > next && next > head)
        {
            return None;
        }
        let dynamic_word = |i: &Instruction| {
            if !matches!(
                i.name()?,
                "buffer_load_format_xy" | "buffer_load_format_xyz" | "buffer_load_format_xyzw"
            ) || self
                .buffer_modes
                .get(&i.offset)
                .is_some_and(|m| m.format.is_some())
            {
                return None;
            }
            match i.fields(true) {
                Fields::Buffer {
                    rsrc:
                        Operand::Scalar {
                            code: r @ 0..=102,
                            dwords: 4,
                        },
                    format: None,
                    lds: false,
                    tfe: false,
                    idxen: true,
                    offen: false,
                    offset: 0,
                    cache,
                    ..
                } if cache == Default::default() => Some(r + 3),
                _ => None,
            }
        };
        let insts = &self.cfg.blocks[head].insts;
        let at = insts
            .iter()
            .rposition(|i| i.name() == Some("buffer_load_format_xyzw"))?;
        let word = dynamic_word(&insts[at])?;
        let source = insts[..at].iter().rposition(|i| {
            i.name() == Some("s_load_dwordx4")
                && self.plain_scalar_load(i.offset)
                && matches!(i.fields(true), Fields::Smem {
                    data: Some(Operand::Scalar { code, dwords: 4 }), cache, ..
                } if code == word - 3 && cache == Default::default())
        })?;
        let tail = &self.cfg.blocks[next].insts;
        if insts[source + 1..]
            .iter()
            .chain(tail)
            .any(|i| i.name().is_some_and(|n| n.starts_with("s_movrel")))
        {
            return None;
        }
        let uses: Vec<_> = tail
            .iter()
            .filter(|i| dynamic_word(i) == Some(word))
            .map(|i| i.offset)
            .collect();
        (!uses.is_empty()).then_some(GuardedFormat {
            head,
            next,
            site: insts[at].offset,
            source: insts[source].offset,
            word,
            uses,
            value: None,
            window: None,
        })
    }

    pub(super) fn prepare_guarded_format(&mut self, offset: usize) {
        if let Some(plan) = self.guarded_formats.last()
            && plan.source == offset
            && self.last_block == Some(plan.head)
            && let Some(&word) = self.cache.get(&super::lower::RegKey::S(plan.word))
        {
            let value = self.native_typed_vsharp(word, None, false, 4);
            self.guarded_formats.last_mut().unwrap().value = Some(value);
        }
    }

    fn reuse_guarded_format(&mut self, rsrc: u8, word: u32, count: usize) -> Option<TypedVSharp> {
        if let Some((sites, resource, typed)) = self.loop_format
            && count == 3
            && rsrc == resource
            && sites.contains(&(self.at as usize))
        {
            return Some(typed);
        }
        if self.guarded_formats.is_empty() || !self.loops.is_empty() {
            return None;
        }
        let block = self.last_block?;
        let at = self.at as usize;
        let mut typed = self
            .guarded_formats
            .iter()
            .rev()
            .find(|p| {
                p.word == rsrc.saturating_add(3)
                    && ((block == p.head && at == p.site)
                        || (block == p.next && p.uses.contains(&at)))
            })?
            .value?;
        if count < 4 {
            let ty = self.b.ty_u32();
            let mask = 0xfff & !((1 << (3 * count)) - 1);
            let restore = self.b.const_u32(mask);
            let keep = self.b.emit_res(OP_BITWISE_AND, ty, &[word, restore]);
            let clear = self.b.const_u32(!mask);
            let kept = self.b.emit_res(OP_BITWISE_AND, ty, &[typed.raw_w3, clear]);
            typed.raw_w3 = self.b.emit_res(OP_BITWISE_OR, ty, &[kept, keep]);
        }
        Some(typed)
    }

    /// A FORMAT the host lacks (0, 78-127, GFX10-only 10_11_11/11_11_10 and 10_10_10_2 SCALED) goes as a 32_UINT access with no records: nothing stored, every channel loads 0.
    /// Word 3 never keeps ADD_TID_ENABLE: the unstrided `V#` takes the index's bytes in the offset.
    pub(super) fn native_typed_vsharp(
        &mut self,
        w3: u32,
        static_fmt: Option<u8>,
        is_store: bool,
        load_channels: usize,
    ) -> TypedVSharp {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c4 = self.b.const_u32(4);
        let is_gfx10_3 = self.opts.target.gfx == HostGfx::Gfx10_3;
        let selector_table = self.compact_indexed_buffers();
        let bytes_of = |f: u32| {
            let entry = gfx10_format_entry(f);
            (0..4).map(|channel| entry >> (6 * channel) & 0x3f).sum::<u32>() / 8
        };
        let host_of = |f: u32| {
            let entry = gfx10_format_entry(f);
            if is_gfx10_3 {
                if entry != 0 { f } else { 0 }
            } else {
                gfx11_buffer_format(f)
            }
        };
        let entry_of = |f: u32| {
            let entry = gfx10_format_entry(f);
            let bytes = bytes_of(f);
            let (host, bytes, channels) = match host_of(f) {
                0 => (20, 4, 0),
                host => (host, bytes, entry >> 28 & 7),
            };
            if selector_table {
                let pass = (1u32 << (4 + channels)) - 1;
                let fill = u32::from(channels < 4) << 23;
                let align = bytes.min(4) - 1;
                pass << 24 | fill | host << 10 | align << 8 | channels << 5 | bytes
            } else {
                let (single, kind, nfmt) = Self::unaligned_split_info(f);
                nfmt << 25 | kind << 23 | single << 19 | host << 12 | channels << 4 | (bytes - 1)
            }
        };
        let static_align_mask = static_fmt.map(|f| {
            let f = u32::from(f);
            if host_of(f) == 0 { 0 } else { bytes_of(f).min(4).saturating_sub(1) }
        });
        let entry = match static_fmt {
            Some(f) => self.b.const_u32(entry_of(u32::from(f))),
            None => {
                // One constant table over the 7-bit FORMAT field: a scalar load where a compare chain took about 60 scalar instructions.
                let var = match self.typed_fmt_var {
                    Some(var) => var,
                    None => {
                        let entries: Vec<u32> = (0..128).map(|f| self.b.const_u32(entry_of(f))).collect();
                        let arr_ty = self.b.ty_array(u32_ty, 128);
                        let table = self.b.const_composite(arr_ty, &entries);
                        let var = self.b.local_var_init(arr_ty, table);
                        self.typed_fmt_var = Some(var);
                        var
                    }
                };
                let fmt = self.buffer_format(w3, None);
                let ptr_ty = self.b.ty_ptr(SC_FUNCTION, u32_ty);
                let ptr = self.b.access_chain(ptr_ty, var, &[fmt]);
                self.b.load(u32_ty, ptr)
            }
        };
        let (bytes, last_byte, align_mask, channels) = if selector_table {
            let bytes = self.entry_field(entry, 0, 5);
            let last = self.b.emit_res(OP_I_SUB, u32_ty, &[bytes, c1]);
            (bytes, last, self.entry_field(entry, 8, 2), self.entry_field(entry, 5, 3))
        } else {
            let last = self.entry_field(entry, 0, 4);
            let bytes = self.b.emit_res(OP_I_ADD, u32_ty, &[last, c1]);
            let mask = self.b.const_u32(3);
            let align = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[last, mask]);
            (bytes, last, align, self.entry_field(entry, 4, 3))
        };
        let none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[channels, zero]);
        let static_four_ch = !is_store
            && static_fmt.is_some_and(|f| host_of(u32::from(f)) != 0 && (gfx10_format_entry(u32::from(f)) >> 28 & 7) == 4);
        let rewrite_ch = if is_store || static_four_ch { 0u32 } else { load_channels.min(4) as u32 };
        let keep3_lo = if is_store {
            0x0000
        } else if static_four_ch {
            0x0FFF
        } else {
            0x0FFF & !((1u32 << (3 * rewrite_ch)) - 1)
        };
        let keep3 = self.b.const_u32(0xC060_0000 | keep3_lo);
        let host_w3 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, keep3]);
        let set3 = self.b.const_u32(self.raw_oob_level());
        let host_w3 = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[host_w3, set3]);
        let c12 = self.b.const_u32(12);
        let fmt_bits = self.host_format_bits();
        let fmt_at = if selector_table { self.b.const_u32(10) } else { c12 };
        let host_fmt = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[entry, fmt_at]);
        let mut raw_w3 = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[host_w3, host_fmt, c12, fmt_bits]);
        let mut filled_mask = None;
        if is_store {
            let in_place = self.b.const_u32(4 | 5 << 3 | 6 << 6 | 7 << 9);
            raw_w3 = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[raw_w3, in_place]);
        } else if !static_four_ch {
            let (sels, filled) = if rewrite_ch == 1 && selector_table {
                let sel = self.entry_field(w3, 0, 3);
                let flags = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[entry, sel]);
                let pass = self.entry_field(flags, 24, 1);
                let pass = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[pass, zero]);
                let filled = self.entry_field(flags, 16, 1);
                (self.b.select(u32_ty, pass, sel, filled), filled)
            } else if rewrite_ch == 1 {
                let c7 = self.b.const_u32(7);
                let sel = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, c7]);
                let ch_end = self.b.emit_res(OP_I_ADD, u32_ty, &[channels, c4]);
                let missing = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[sel, ch_end]);
                let is_w = self.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, c7]);
                let fill = self.b.select(u32_ty, is_w, c1, zero);
                let sels = self.b.select(u32_ty, missing, fill, sel);
                let filled = self.b.select(u32_ty, missing, fill, zero);
                (sels, filled)
            } else {
                self.packed_selectors(w3, channels, rewrite_ch)
            };
            let sels = self.b.select(u32_ty, none, zero, sels);
            raw_w3 = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[raw_w3, sels]);
            filled_mask = Some(filled);
        }
        let split = if selector_table { SplitFormat::Descriptor(w3) } else { SplitFormat::Packed(entry) };
        TypedVSharp { split, raw_w3, channels, last_byte, bytes, align_mask, static_align_mask, none, filled_mask }
    }

    fn packed_selectors(&mut self, word: u32, channels: u32, count: u32) -> (u32, u32) {
        let ty = self.b.ty_u32();
        let mask = (1 << (3 * count)) - 1;
        let lanes = mask / 7;
        let selectors = self.b.const_u32(mask);
        let low_bits = self.b.const_u32(3 * lanes);
        let high_bits = self.b.const_u32(4 * lanes);
        let repeat = self.b.const_u32(lanes);
        let one = self.b.const_u32(1);
        let two = self.b.const_u32(2);
        let four = self.b.const_u32(4);
        let seven = self.b.const_u32(7);
        let low = self.b.emit_res(OP_BITWISE_AND, ty, &[word, low_bits]);
        let high = self.b.emit_res(OP_BITWISE_AND, ty, &[word, high_bits]);
        let bias = self.b.emit_res(OP_I_SUB, ty, &[four, channels]);
        let bias = self.b.emit_res(OP_I_MUL, ty, &[bias, repeat]);
        let carries = self.b.emit_res(OP_I_ADD, ty, &[low, bias]);
        let missing = self.b.emit_res(OP_BITWISE_AND, ty, &[carries, high]);
        let missing = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, ty, &[missing, two]);
        let clear = self.b.emit_res(OP_I_MUL, ty, &[missing, seven]);
        let keep = self.b.emit_res(OP_BITWISE_XOR, ty, &[selectors, clear]);
        let kept = self.b.emit_res(OP_BITWISE_AND, ty, &[word, keep]);
        let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, ty, &[word, one]);
        let both = self.b.emit_res(OP_BITWISE_AND, ty, &[shifted, word]);
        let filled = self.b.emit_res(OP_BITWISE_AND, ty, &[both, missing]);
        let sels = self.b.emit_res(OP_BITWISE_OR, ty, &[kept, filled]);
        (sels, filled)
    }

    /// The width of a buffer `V#`'s FORMAT field on the host: 7 bits on GFX10.3, 6 after.
    fn host_format_bits(&mut self) -> u32 {
        self.b.const_u32(if self.opts.target.gfx == HostGfx::Gfx10_3 { 7 } else { 6 })
    }

    fn raw_oob_level(&self) -> u32 {
        if self.opts.target.gfx == HostGfx::Gfx10_3 { 0x3100_0000 } else { 0x3000_0000 }
    }

    fn unaligned_split_info(f: u32) -> (u32, u32, u32) {
        if gfx11_buffer_format(f) == 0 {
            return (5, 0, 0);
        }
        let nfmt = gfx10_format_entry(f) >> 24 & 7;
        let (single, kind) = match f {
            14..=19 => (gfx11_buffer_format(f - 13), 1),
            56..=61 => (gfx11_buffer_format(f - 55), 1),
            23..=29 => (gfx11_buffer_format(f - 16), 2),
            65..=71 => (gfx11_buffer_format(f - 58), 2),
            20..=22 | 62..=64 | 72..=77 => (5, 3),
            _ => (5, 0),
        };
        (single, kind, nfmt)
    }

    fn lookup_unaligned_split(&mut self, split: SplitFormat, static_fmt: Option<u8>) -> (u32, u32, u32) {
        let w3 = match split {
            SplitFormat::Packed(entry) => {
                return (self.entry_field(entry, 19, 4), self.entry_field(entry, 23, 2), self.entry_field(entry, 25, 3));
            }
            SplitFormat::Descriptor(w3) => w3,
        };
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        if let Some(f) = static_fmt {
            let (single, kind, nfmt) = Self::unaligned_split_info(u32::from(f));
            return (self.b.const_u32(single), self.b.const_u32(kind), self.b.const_u32(nfmt));
        }
        let fmt = self.buffer_format(w3, None);
        let in_range = |ctx: &mut Self, lo: u32, hi: u32| {
            let lo_c = ctx.b.const_u32(lo);
            let span = ctx.b.const_u32(hi - lo);
            let d = ctx.b.emit_res(OP_I_SUB, u32_ty, &[fmt, lo_c]);
            (d, ctx.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[d, span]))
        };
        let (c0, c1, c2, c3, c4, c5, c7) = (
            self.b.const_u32(0),
            self.b.const_u32(1),
            self.b.const_u32(2),
            self.b.const_u32(3),
            self.b.const_u32(4),
            self.b.const_u32(5),
            self.b.const_u32(7),
        );
        let mut single = c5;
        let mut kind = c0;
        let mut nfmt = c0;
        for (lo, hi) in [(14, 19), (56, 61)] {
            let (d, hit) = in_range(self, lo, hi);
            let s = self.b.emit_res(OP_I_ADD, u32_ty, &[d, c1]);
            single = self.b.select(u32_ty, hit, s, single);
            kind = self.b.select(u32_ty, hit, c1, kind);
        }
        for (lo, hi) in [(23, 29), (65, 71)] {
            let (d, hit) = in_range(self, lo, hi);
            let s = self.b.emit_res(OP_I_ADD, u32_ty, &[d, c7]);
            single = self.b.select(u32_ty, hit, s, single);
            kind = self.b.select(u32_ty, hit, c2, kind);
        }
        for (lo, hi) in [(20, 22), (62, 64), (72, 74), (75, 77)] {
            let (d, hit) = in_range(self, lo, hi);
            let nf = self.b.emit_res(OP_I_ADD, u32_ty, &[d, c4]);
            single = self.b.select(u32_ty, hit, c5, single);
            kind = self.b.select(u32_ty, hit, c3, kind);
            nfmt = self.b.select(u32_ty, hit, nf, nfmt);
        }
        (single, kind, nfmt)
    }

    #[allow(clippy::too_many_arguments)]
    fn native_unaligned_typed_store(
        &mut self,
        flags: u32,
        count: usize,
        d16: bool,
        static_fmt: Option<u8>,
        typed: &TypedVSharp,
        uctx: NativeUnaligned,
        raw_four: [u32; 4],
    ) {
        let static_unaligned_kind = static_fmt.map(|f| Self::unaligned_split_info(u32::from(f)).1);
        if static_unaligned_kind == Some(0) {
            return;
        }
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();
        let zero = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c2 = self.b.const_u32(2);
        let c3 = self.b.const_u32(3);
        let c4 = self.b.const_u32(4);
        let c12 = self.b.const_u32(12);
        let oob_voff = self.b.const_u32(0x8000_0000);

        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_VOTE);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let any_unaligned = self.b.emit_res(OP_GROUP_NON_UNIFORM_ANY, bool_ty, &[scope, uctx.unaligned]);
        let (unaligned_lbl, done_lbl) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(done_lbl);
        self.b.branch_cond(any_unaligned, unaligned_lbl, done_lbl);
        self.b.label(unaligned_lbl);
        self.invalidate_cache();

        let (single_host_fmt, unaligned_kind, nfmt) = self.lookup_unaligned_split(typed.split, static_fmt);

        let is_raw32 = match static_unaligned_kind {
            Some(3) => self.b.const_bool(true),
            Some(_) => self.b.const_bool(false),
            None => self.b.emit_res(OP_I_EQUAL, bool_ty, &[unaligned_kind, c3]),
        };
        let can_split = match static_unaligned_kind {
            Some(1) => self.b.const_bool(true),
            Some(2) => {
                let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[uctx.disp32, c1]);
                self.b.emit_res(OP_I_EQUAL, bool_ty, &[odd, zero])
            }
            Some(_) => self.b.const_bool(false),
            None => {
                let is1 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[unaligned_kind, c1]);
                let is2 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[unaligned_kind, c2]);
                let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[uctx.disp32, c1]);
                let even = self.b.emit_res(OP_I_EQUAL, bool_ty, &[odd, zero]);
                let s2 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is2, even]);
                self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is1, s2])
            }
        };
        let handled = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[can_split, is_raw32]);
        let lane_ok = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[uctx.unaligned, handled]);
        let any_ok = self.b.emit_res(OP_GROUP_NON_UNIFORM_ANY, bool_ty, &[scope, lane_ok]);
        let (ok_lbl, ok_end) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(ok_end);
        self.b.branch_cond(any_ok, ok_lbl, ok_end);
        self.b.label(ok_lbl);
        self.invalidate_cache();

        let chan_step = self.b.select(u32_ty, is_raw32, c4, unaligned_kind);
        let fmt_bits = self.host_format_bits();
        let single_w3 = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[typed.raw_w3, single_host_fmt, c12, fmt_bits]);
        let single_desc = self.b.composite_construct(uvec4_ty, &[uctx.aligned_w0, uctx.adj_w1, uctx.raw_records, single_w3]);
        let raw_w3 = self.b.const_u32(4 | 5 << 3 | 6 << 6 | 7 << 9 | 22 << 12 | self.raw_oob_level());
        let raw_desc = self.b.composite_construct(uvec4_ty, &[uctx.aligned_w0, uctx.adj_w1, uctx.raw_records, raw_w3]);
        let mut raw_flags = RAW_DESC_DIM_BUFFER;
        if self.coherent {
            raw_flags |= RAW_DESC_FLAG_COHERENT;
        }
        let four_vec = (count > 1).then(|| self.b.composite_construct(uvec4_ty, &raw_four));

        let k_var = self.b.temp_var(u32_ty, zero);
        let (hdr, body, cont, merge) = (self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id());
        self.b.branch(hdr);
        self.b.label(hdr);
        let k = self.b.load(u32_ty, k_var);
        let more = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[k, typed.channels]);
        self.b.loop_merge(merge, cont);
        self.b.branch_cond(more, body, merge);
        self.b.label(body);
        let step = self.b.emit_res(OP_I_MUL, u32_ty, &[k, chan_step]);
        let ch_off = self.b.emit_res(OP_I_ADD, u32_ty, &[uctx.disp32, step]);
        let ch_voff = self.b.select(u32_ty, lane_ok, ch_off, oob_voff);
        let val_k = match four_vec {
            Some(vec) => self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[vec, k]),
            None => {
                let is0 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[k, zero]);
                self.b.select(u32_ty, is0, raw_four[0], zero)
            }
        };
        if static_unaligned_kind == Some(3) {
            let word = if d16 { self.d16_widen_raw32(val_k, nfmt) } else { val_k };
            self.native_store(raw_flags, raw_desc, [ch_voff, zero, zero], 0, &[word]);
        } else if matches!(static_unaligned_kind, Some(1) | Some(2)) {
            if d16 {
                self.native_store(flags, single_desc, [ch_voff, zero, zero], 0, &[val_k, zero]);
            } else {
                self.native_store(flags, single_desc, [ch_voff, zero, zero], 0, &[val_k, zero, zero, zero]);
            }
        } else {
            let (raw_lbl, split_lbl, end_lbl) = (self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id());
            self.b.selection_merge(end_lbl);
            self.b.branch_cond(is_raw32, raw_lbl, split_lbl);
            self.b.label(raw_lbl);
            let word = if d16 { self.d16_widen_raw32(val_k, nfmt) } else { val_k };
            self.native_store(raw_flags, raw_desc, [ch_voff, zero, zero], 0, &[word]);
            self.b.branch(end_lbl);
            self.b.label(split_lbl);
            if d16 {
                self.native_store(flags, single_desc, [ch_voff, zero, zero], 0, &[val_k, zero]);
            } else {
                self.native_store(flags, single_desc, [ch_voff, zero, zero], 0, &[val_k, zero, zero, zero]);
            }
            self.b.branch(end_lbl);
            self.b.label(end_lbl);
        }
        self.b.branch(cont);
        self.b.label(cont);
        let next_k = self.b.emit_res(OP_I_ADD, u32_ty, &[k, c1]);
        self.b.store(k_var, next_k);
        self.b.branch(hdr);
        self.b.label(merge);
        self.b.branch(ok_end);
        self.b.label(ok_end);
        self.invalidate_cache();

        self.b.branch(done_lbl);
        self.b.label(done_lbl);
        self.invalidate_cache();
    }

    fn native_unaligned_typed_load(
        &mut self,
        count: usize,
        d16: bool,
        static_fmt: Option<u8>,
        typed: &TypedVSharp,
        uctx: NativeUnaligned,
        loaded: &mut [u32],
    ) {
        let static_unaligned_kind = static_fmt.map(|f| Self::unaligned_split_info(u32::from(f)).1);
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();
        let zero = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c2 = self.b.const_u32(2);
        let c3 = self.b.const_u32(3);
        let c4 = self.b.const_u32(4);
        let c6 = self.b.const_u32(6);
        let c12 = self.b.const_u32(12);
        let c16 = self.b.const_u32(16);
        let oob_voff = self.b.const_u32(0x8000_0000);

        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_VOTE);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let any_unaligned = self.b.emit_res(OP_GROUP_NON_UNIFORM_ANY, bool_ty, &[scope, uctx.unaligned]);
        let loaded_vars: Vec<u32> = loaded
            .iter()
            .map(|&v| {
                let var = self.b.local_var(u32_ty);
                self.b.store(var, v);
                var
            })
            .collect();

        let (unaligned_lbl, done_lbl) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(done_lbl);
        self.b.branch_cond(any_unaligned, unaligned_lbl, done_lbl);
        self.b.label(unaligned_lbl);
        self.invalidate_cache();

        let mut raw_flags = RAW_DESC_DIM_BUFFER;
        if self.coherent {
            raw_flags |= RAW_DESC_FLAG_COHERENT;
        }
        let u8_flags = raw_flags | RAW_DESC_FLAG_FORMAT;
        let single_load_flags = u8_flags | if d16 { RAW_DESC_FLAG_D16 } else { 0 };

        let write_comp = |ctx: &mut Self, c: u32, val: u32, lane_ok: u32| {
            for (r, &var) in loaded_vars.iter().enumerate() {
                let rc = ctx.b.const_u32(r as u32);
                let old = ctx.b.load(u32_ty, var);
                if d16 {
                    let reg_idx = ctx.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[c, c1]);
                    let hit = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[reg_idx, rc]);
                    let take = ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[lane_ok, hit]);
                    let half_bit = ctx.b.emit_res(OP_BITWISE_AND, u32_ty, &[c, c1]);
                    let at = ctx.b.emit_res(OP_I_MUL, u32_ty, &[half_bit, c16]);
                    let ins = ctx.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[old, val, at, c16]);
                    let next = ctx.b.select(u32_ty, take, ins, old);
                    ctx.b.store(var, next);
                } else {
                    let hit = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[c, rc]);
                    let take = ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[lane_ok, hit]);
                    let next = ctx.b.select(u32_ty, take, val, old);
                    ctx.b.store(var, next);
                }
            }
        };

        if static_unaligned_kind != Some(0) {
            let (single_host_fmt, unaligned_kind, nfmt) = self.lookup_unaligned_split(typed.split, static_fmt);

            let is_raw32 = match static_unaligned_kind {
                Some(3) => self.b.const_bool(true),
                Some(_) => self.b.const_bool(false),
                None => self.b.emit_res(OP_I_EQUAL, bool_ty, &[unaligned_kind, c3]),
            };
            let can_split = match static_unaligned_kind {
                Some(1) => self.b.const_bool(true),
                Some(2) => {
                    let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[uctx.disp32, c1]);
                    self.b.emit_res(OP_I_EQUAL, bool_ty, &[odd, zero])
                }
                Some(_) => self.b.const_bool(false),
                None => {
                    let is1 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[unaligned_kind, c1]);
                    let is2 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[unaligned_kind, c2]);
                    let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[uctx.disp32, c1]);
                    let even = self.b.emit_res(OP_I_EQUAL, bool_ty, &[odd, zero]);
                    let s2 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is2, even]);
                    self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is1, s2])
                }
            };
            let handled = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[can_split, is_raw32]);
            let lane_ok = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[uctx.unaligned, handled]);
            let any_ok = self.b.emit_res(OP_GROUP_NON_UNIFORM_ANY, bool_ty, &[scope, lane_ok]);
            let (ok_lbl, ok_end) = (self.b.alloc_id(), self.b.alloc_id());
            self.b.selection_merge(ok_end);
            self.b.branch_cond(any_ok, ok_lbl, ok_end);
            self.b.label(ok_lbl);
            self.invalidate_cache();

            let chan_step = self.b.select(u32_ty, is_raw32, c4, unaligned_kind);
            let fmt_bits = self.host_format_bits();
            let single_w3_base = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[typed.raw_w3, single_host_fmt, c12, fmt_bits]);
            let raw_w3 = self.b.const_u32(4 | 5 << 3 | 6 << 6 | 7 << 9 | 22 << 12 | self.raw_oob_level());
            let raw_desc = self.b.composite_construct(uvec4_ty, &[uctx.aligned_w0, uctx.adj_w1, uctx.raw_records, raw_w3]);
            let is_float = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, c6]);
            let one_f = self.b.const_u32(1.0_f32.to_bits());
            let one_val = self.b.select(u32_ty, is_float, one_f, c1);

            let emit_comp = |ctx: &mut Self, c: u32| {
                let at3 = ctx.b.emit_res(OP_I_MUL, u32_ty, &[c, c3]);
                let sel = ctx.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[typed.raw_w3, at3, c3]);
                let in_ch = ctx.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[sel, c4]);
                let ch = ctx.b.emit_res(OP_BITWISE_AND, u32_ty, &[sel, c3]);
                let is_one = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, c1]);
                let step = ctx.b.emit_res(OP_I_MUL, u32_ty, &[ch, chan_step]);
                let read_ch = ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[lane_ok, in_ch]);
                let base = ctx.b.select(u32_ty, read_ch, uctx.disp32, oob_voff);
                let ch_voff = ctx.b.emit_res(OP_I_ADD, u32_ty, &[base, step]);

                let val = if static_unaligned_kind == Some(3) {
                    let word = ctx.native_load(raw_flags, raw_desc, [ch_voff, zero, zero], 0, 1)[0];
                    let fallback = ctx.b.select(u32_ty, is_one, one_val, zero);
                    let v = ctx.b.select(u32_ty, in_ch, word, fallback);
                    if d16 { ctx.d16_narrow_raw32(v, nfmt) } else { v }
                } else if matches!(static_unaligned_kind, Some(1) | Some(2)) {
                    let sel_const = ctx.b.select(u32_ty, is_one, c1, zero);
                    let sel0 = ctx.b.select(u32_ty, in_ch, c4, sel_const);
                    let ch_w3 = ctx.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[single_w3_base, sel0, zero, c12]);
                    let ch_desc = ctx.b.composite_construct(uvec4_ty, &[uctx.aligned_w0, uctx.adj_w1, uctx.raw_records, ch_w3]);
                    ctx.native_load(single_load_flags, ch_desc, [ch_voff, zero, zero], 0, 1)[0]
                } else {
                    let val_var = ctx.b.temp_var(u32_ty, zero);
                    let (raw_lbl, split_lbl, end_lbl) = (ctx.b.alloc_id(), ctx.b.alloc_id(), ctx.b.alloc_id());
                    ctx.b.selection_merge(end_lbl);
                    ctx.b.branch_cond(is_raw32, raw_lbl, split_lbl);
                    ctx.b.label(raw_lbl);
                    let word = ctx.native_load(raw_flags, raw_desc, [ch_voff, zero, zero], 0, 1)[0];
                    let fallback = ctx.b.select(u32_ty, is_one, one_val, zero);
                    let v = ctx.b.select(u32_ty, in_ch, word, fallback);
                    let v = if d16 { ctx.d16_narrow_raw32(v, nfmt) } else { v };
                    ctx.b.store(val_var, v);
                    ctx.b.branch(end_lbl);
                    ctx.b.label(split_lbl);
                    let sel_const = ctx.b.select(u32_ty, is_one, c1, zero);
                    let sel0 = ctx.b.select(u32_ty, in_ch, c4, sel_const);
                    let ch_w3 = ctx.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[single_w3_base, sel0, zero, c12]);
                    let ch_desc = ctx.b.composite_construct(uvec4_ty, &[uctx.aligned_w0, uctx.adj_w1, uctx.raw_records, ch_w3]);
                    let v = ctx.native_load(single_load_flags, ch_desc, [ch_voff, zero, zero], 0, 1)[0];
                    ctx.b.store(val_var, v);
                    ctx.b.branch(end_lbl);
                    ctx.b.label(end_lbl);
                    ctx.b.load(u32_ty, val_var)
                };
                write_comp(ctx, c, val, lane_ok);
            };

            if count == 1 {
                emit_comp(self, zero);
            } else {
                let count_c = self.b.const_u32(count as u32);
                let c_var = self.b.temp_var(u32_ty, zero);
                let (hdr, body, cont, merge) = (self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id());
                self.b.branch(hdr);
                self.b.label(hdr);
                let c = self.b.load(u32_ty, c_var);
                let more = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[c, count_c]);
                self.b.loop_merge(merge, cont);
                self.b.branch_cond(more, body, merge);
                self.b.label(body);
                emit_comp(self, c);
                self.b.branch(cont);
                self.b.label(cont);
                let next_c = self.b.emit_res(OP_I_ADD, u32_ty, &[c, c1]);
                self.b.store(c_var, next_c);
                self.b.branch(hdr);
                self.b.label(merge);
            }
            self.b.branch(ok_end);
            self.b.label(ok_end);
            self.invalidate_cache();
        }

        if let Some(f) = static_fmt
            && matches!(static_unaligned_kind, Some(0) | Some(2))
        {
            let lane_static = if static_unaligned_kind == Some(2) {
                let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[uctx.disp32, c1]);
                let is_odd = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[odd, zero]);
                self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[uctx.unaligned, is_odd])
            } else {
                uctx.unaligned
            };
            let any_static = self.b.emit_res(OP_GROUP_NON_UNIFORM_ANY, bool_ty, &[scope, lane_static]);
            let (st_lbl, st_end) = (self.b.alloc_id(), self.b.alloc_id());
            self.b.selection_merge(st_end);
            self.b.branch_cond(any_static, st_lbl, st_end);
            self.b.label(st_lbl);
            self.invalidate_cache();

            let u8_fmt = self.b.const_u32(5); // 8_UINT
            let fmt_bits = self.host_format_bits();
            let u8_w3 = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[typed.raw_w3, u8_fmt, c12, fmt_bits]);
            let u8_w3 = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[u8_w3, c4, zero, c12]);
            let u8_desc = self.b.composite_construct(uvec4_ty, &[uctx.aligned_w0, uctx.adj_w1, uctx.raw_records, u8_w3]);
            let entry = gfx10_format_entry(u32::from(f));
            let elem_bytes = (0..4).map(|ch| entry >> (6 * ch) & 0x3f).sum::<u32>() / 8;
            let nfmt_val = entry >> 24 & 7;
            let mut words = [zero; 4];
            let voff = self.b.select(u32_ty, lane_static, uctx.disp32, oob_voff);
            for b in 0..elem_bytes {
                let byte_v = self.native_load(u8_flags, u8_desc, [voff, zero, zero], b, 1)[0];
                let shift = self.b.const_u32((b & 3) * 8);
                let shifted = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[byte_v, shift]);
                words[(b / 4) as usize] = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[words[(b / 4) as usize], shifted]);
            }
            let decoded = self.decode_formatted_static(words, typed.raw_w3, f, count);
            let nfmt_c = self.b.const_u32(nfmt_val);
            for (c_idx, &ch_val) in decoded.iter().enumerate().take(count) {
                let val = if d16 { self.d16_load_half(ch_val, nfmt_c) } else { ch_val };
                let cc = self.b.const_u32(c_idx as u32);
                write_comp(self, cc, val, lane_static);
            }
            self.b.branch(st_end);
            self.b.label(st_end);
            self.invalidate_cache();
        }

        self.b.branch(done_lbl);
        self.b.label(done_lbl);
        self.invalidate_cache();
        for (slot, &var) in loaded.iter_mut().zip(&loaded_vars) {
            *slot = self.b.load(u32_ty, var);
        }
    }

    fn d16_narrow_raw32(&mut self, value: u32, nfmt: u32) -> u32 {
        let (u32_ty, f32_ty, bool_ty, vec2_ty) = (self.b.ty_u32(), self.b.ty_f32(), self.b.ty_bool(), self.b.ty_vec2_f32());
        let zero = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c5 = self.b.const_u32(5);
        let c6 = self.b.const_u32(6);
        let c13 = self.b.const_u32(13);
        let c16 = self.b.const_u32(16);
        let c23 = self.b.const_u32(23);
        let max_u = self.b.const_u32(0xffff);
        let uint = self.b.glsl(u32_ty, GLSL_U_MIN, &[value, max_u]);
        let min_s = self.b.const_u32(0xffff_8000);
        let max_s = self.b.const_u32(0x7fff);
        let clamped_s = self.b.glsl(u32_ty, GLSL_S_CLAMP, &[value, min_s, max_s]);
        let sint = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[clamped_s, max_u]);
        let f = self.b.bitcast(f32_ty, value);
        let zf = self.b.const_f32(0.0);
        let v2 = self.b.composite_construct(vec2_ty, &[f, zf]);
        let rtz = self.b.glsl(u32_ty, GLSL_PACK_HALF_2X16, &[v2]);
        let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[f]);
        let sign_bit = self.b.const_u32(0x8000);
        let high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[value, c16]);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[high, sign_bit]);
        let mant = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[value, zero, c23]);
        let payload = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[mant, c13]);
        let payload = self.b.glsl(u32_ty, GLSL_U_MAX, &[payload, c1]);
        let inf = self.b.const_u32(0x7c00);
        let nan_bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, inf]);
        let nan_bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[nan_bits, payload]);
        let flt = self.b.select(u32_ty, nan, nan_bits, rtz);
        let is_sint = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, c5]);
        let is_flt = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, c6]);
        let res = self.b.select(u32_ty, is_sint, sint, uint);
        self.b.select(u32_ty, is_flt, flt, res)
    }

    fn d16_widen_raw32(&mut self, half: u32, nfmt: u32) -> u32 {
        let (u32_ty, f32_ty, bool_ty, vec2_ty) = (self.b.ty_u32(), self.b.ty_f32(), self.b.ty_bool(), self.b.ty_vec2_f32());
        let zero = self.b.const_u32(0);
        let c5 = self.b.const_u32(5);
        let c6 = self.b.const_u32(6);
        let c16 = self.b.const_u32(16);
        let sint = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[half, zero, c16]);
        let v2 = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[half]);
        let f = self.b.composite_extract(f32_ty, v2, 0);
        let widened = self.b.bitcast(u32_ty, f);
        let flt = self.keep_typed_half_nan(half, widened);
        let is_sint = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, c5]);
        let is_flt = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, c6]);
        let res = self.b.select(u32_ty, is_sint, sint, half);
        self.b.select(u32_ty, is_flt, flt, res)
    }

    pub(super) fn native_load(&mut self, flags: u32, desc: u32, [voff, soff, index]: [u32; 3], base: u32, n: usize) -> Vec<u32> {
        let u32_ty = self.b.ty_u32();
        self.uses_raw_desc = true;
        let ext = self.b.radv_raw_desc_ext();
        let flags = self.b.const_u32(flags);
        let base = self.b.const_u32(base);
        let ty = if n == 1 { u32_ty } else { self.b.ty_vec(u32_ty, n as u32) };
        let v = self.b.ext_inst(ty, ext, RADV_RAW_DESC_BUFFER_LOAD, &[flags, desc, voff, soff, index, base]);
        if n == 1 {
            return vec![v];
        }
        (0..n).map(|c| self.b.composite_extract(u32_ty, v, c as u32)).collect()
    }

    fn native_store(&mut self, flags: u32, desc: u32, [voff, soff, index]: [u32; 3], base: u32, vals: &[u32]) {
        let u32_ty = self.b.ty_u32();
        let void_ty = self.b.ty_void();
        self.uses_raw_desc = true;
        let ext = self.b.radv_raw_desc_ext();
        let flags = self.b.const_u32(flags);
        let base = self.b.const_u32(base);
        let data = if vals.len() == 1 {
            vals[0]
        } else {
            let ty = self.b.ty_vec(u32_ty, vals.len() as u32);
            self.b.composite_construct(ty, vals)
        };
        self.b.ext_inst(void_ty, ext, RADV_RAW_DESC_BUFFER_STORE, &[flags, desc, voff, soff, index, base, data]);
    }

    #[allow(clippy::too_many_arguments)]
    fn native_buffer_atomic(
        &mut self,
        op_kind: u32,
        glc: bool,
        data_reg: u8,
        v: [u32; 4],
        [vindex, voffset, soff]: [u32; 3],
        offset: u16,
        offen: bool,
        idxen: bool,
        known: KnownModes,
    ) {
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let desc = self.native_raw_vsharp(v, false, known);
        let voff = if offen { voffset } else { zero };
        let index = if known.ignores_index() {
            zero
        } else {
            self.with_lane_known(v[3], if idxen { vindex } else { zero }, !idxen, known.add_tid)
        };
        // GFX10 buffer_atomic_cmpswap: vdata[0] is the value to store, vdata[1] the compare.
        let mut data = vec![self.read_vgpr(data_reg)];
        if op_kind == RAW_DESC_ATOMIC_CMPSWAP {
            data.push(self.read_vgpr(data_reg.saturating_add(1)));
        }
        let res_var = self.b.temp_var(u32_ty, zero);
        self.uses_raw_desc = true;
        let ext = self.b.radv_raw_desc_ext();
        let flags = self.b.const_u32(RAW_DESC_DIM_BUFFER | op_kind << 4);
        let base = self.b.const_u32(u32::from(offset));
        let args: Vec<u32> = [flags, desc, voff, soff, index, base].into_iter().chain(data).collect();
        self.emit_guarded(|ctx| {
            let old = ctx.b.ext_inst(u32_ty, ext, RADV_RAW_DESC_BUFFER_ATOMIC, &args);
            ctx.b.store(res_var, old);
        });
        if glc {
            let old = self.b.load(u32_ty, res_var);
            self.write_vgpr(data_reg, old);
        }
    }

    fn card_missed(&mut self, why: [Option<u32>; 4]) {
        let Some(counts) = self.opts.card_missed else {
            return;
        };
        let u32_ty = self.b.ty_u32();
        let scope = self.b.const_u32(SCOPE_DEVICE);
        let order = self.b.const_u32(MEM_SEM_NONE);
        let (zero, one) = (self.b.const_u32(0), self.b.const_u32(1));
        for (reason, held) in why.into_iter().enumerate() {
            let Some(held) = held else {
                continue;
            };
            let failed = self.b.select(u32_ty, held, zero, one);
            let at = self.b.const_u64(counts + 4 * reason as u64);
            let word = self.title_word(at);
            self.b.emit_res(OP_ATOMIC_I_ADD, u32_ty, &[word, scope, order, failed]);
        }
    }

    fn card_coords(&mut self, vindex: u32) -> (u32, u32, u32) {
        let i32_ty = self.b.ty_i32();
        let ivec4_ty = self.b.ty_ivec4();
        let zero_i = self.b.const_i32(0);
        let index = self.b.bitcast(i32_ty, vindex);
        let coords = self.b.composite_construct(ivec4_ty, &[index, zero_i, zero_i, zero_i]);
        // Device scope, as the translation's own loads and stores of title memory have: a program's
        // waves read what other waves of the same dispatch store (measured: FormulaOperation).
        let flags = self.b.const_u32(RAW_DESC_DIM_BUFFER | RAW_DESC_RET_F32 << 14 | RAW_DESC_FLAG_COHERENT);
        (flags, coords, zero_i)
    }

    fn card_load(&mut self, desc: u32, vindex: u32) -> [u32; 4] {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let vec4_ty = self.b.ty_vec4_f32();
        self.uses_raw_desc = true;
        let (flags, coords, zero_i) = self.card_coords(vindex);
        let ext = self.b.radv_raw_desc_ext();
        let texel = self.b.ext_inst(vec4_ty, ext, RADV_RAW_DESC_UAV_LOAD, &[flags, desc, coords, zero_i]);
        std::array::from_fn(|c| {
            let f = self.b.composite_extract(f32_ty, texel, c as u32);
            self.b.bitcast(u32_ty, f)
        })
    }

    /// Channels the instruction does not store are 0, as the console fills them; the card takes a two-channel format's Y from the fourth value (RX 9070 XT).
    fn card_store(&mut self, desc: u32, vindex: u32, vals: &[u32; 4], comps: usize, format_channels: u32) {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let vec4_ty = self.b.ty_vec4_f32();
        let void_ty = self.b.ty_void();
        self.uses_raw_desc = true;
        let zero = self.b.const_u32(0);
        let mut given: [u32; 4] = std::array::from_fn(|c| if c < comps { vals[c] } else { zero });
        let c2 = self.b.const_u32(2);
        let two = self.b.emit_res(OP_I_EQUAL, bool_ty, &[format_channels, c2]);
        given[3] = self.b.select(u32_ty, two, given[1], given[3]);
        let channels: Vec<u32> = given.iter().map(|&v| self.b.bitcast(f32_ty, v)).collect();
        let data = self.b.composite_construct(vec4_ty, &channels);
        let ext = self.b.radv_raw_desc_ext();
        self.emit_guarded(|ctx| {
            let (flags, coords, zero_i) = ctx.card_coords(vindex);
            let _ = ctx.b.ext_inst(void_ty, ext, RADV_RAW_DESC_UAV_STORE, &[flags, desc, coords, zero_i, data]);
        });
    }

    fn buffer_format(&mut self, w3: u32, static_fmt: Option<u8>) -> u32 {
        if let Some(f) = static_fmt {
            return self.b.const_u32(u32::from(f));
        }
        let u32_ty = self.b.ty_u32();
        let c12 = self.b.const_u32(12);
        let c7 = self.b.const_u32(7);
        self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, c12, c7])
    }

    fn formatted_byte_count(&mut self, w3: u32, static_fmt: Option<u8>) -> u32 {
        if let Some(fmt) = static_fmt {
            let entry = gfx10_format_entry(u32::from(fmt));
            let bits = (0..4).map(|channel| (entry >> (6 * channel)) & 0x3f).sum::<u32>();
            return self.b.const_u32(bits / 8);
        }
        let u32_ty = self.b.ty_u32();
        let fmt = self.buffer_format(w3, None);
        let entry = self.format_entry(fmt);
        let widths: Vec<u32> = (0..4).map(|channel| self.entry_field(entry, 6 * channel, 6)).collect();
        let s01 = self.b.emit_res(OP_I_ADD, u32_ty, &[widths[0], widths[1]]);
        let s012 = self.b.emit_res(OP_I_ADD, u32_ty, &[s01, widths[2]]);
        let bits = self.b.emit_res(OP_I_ADD, u32_ty, &[s012, widths[3]]);
        let shift = self.b.const_u32(3);
        self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, shift])
    }

    pub(crate) fn d16_ints(&mut self, fmt: u32) -> (u32, u32) {
        let bool_ty = self.b.ty_bool();
        let entry = self.format_entry(fmt);
        let nfmt = self.entry_field(entry, 24, 3);
        let c4 = self.b.const_u32(4);
        let c5 = self.b.const_u32(5);
        let is_uint = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, c4]);
        let is_sint = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, c5]);
        (self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is_uint, is_sint]), is_sint)
    }

    /// A `d16` formatted load channel narrowed to its half as `d16_load_half` does (RDNA2): UINT/SINT saturate, SCALED rounds to nearest even, others toward zero, NaN keeps sign and high payload bits (at least 1);
    /// in integer arithmetic, since GLSL leaves `packHalf2x16` rounding and NaNs to the driver.
    fn d16_load_half(&mut self, value: u32, nfmt: u32) -> u32 {
        let (u32_ty, bool_ty) = (self.b.ty_u32(), self.b.ty_bool());
        let k = |ctx: &mut Self, v: u32| ctx.b.const_u32(v);
        let (c0, c1) = (k(self, 0), k(self, 1));
        let max_u = k(self, 0xffff);
        let uint = self.b.glsl(u32_ty, GLSL_U_MIN, &[value, max_u]);
        let (min_s, max_s) = (k(self, 0xffff_8000), k(self, 0x7fff));
        let below = self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[value, min_s]);
        let above = self.b.emit_res(OP_S_GREATER_THAN, bool_ty, &[value, max_s]);
        let sint = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[value, max_u]);
        let sint = self.b.select(u32_ty, above, max_s, sint);
        let sint_min = k(self, 0x8000);
        let sint = self.b.select(u32_ty, below, sint_min, sint);
        let c16 = k(self, 16);
        let sign_bit = k(self, 0x8000);
        let high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[value, c16]);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[high, sign_bit]);
        let abs_mask = k(self, 0x7fff_ffff);
        let abs = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[value, abs_mask]);
        let c23 = k(self, 23);
        let exp = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[abs, c23]);
        let mant = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[abs, c0, c23]);
        let has_lead = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[exp, c0]);
        let lead = k(self, 0x80_0000);
        let lead = self.b.select(u32_ty, has_lead, lead, c0);
        let sig = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[mant, lead]);
        // A normal half from exponent 113 (2^-14): 13 bits go. Below, a denormal: 126 - exp bits,
        // at most 25, past which nothing of a 24-bit significand is left or rounds up.
        let c113 = k(self, 113);
        let normal = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[exp, c113]);
        let c126 = k(self, 126);
        let c25 = k(self, 25);
        let low_exp = self.b.glsl(u32_ty, GLSL_U_MIN, &[exp, c113]);
        let denormal_shift = self.b.emit_res(OP_I_SUB, u32_ty, &[c126, low_exp]);
        let denormal_shift = self.b.glsl(u32_ty, GLSL_U_MIN, &[denormal_shift, c25]);
        let c13 = k(self, 13);
        let shift = self.b.select(u32_ty, normal, c13, denormal_shift);
        let over = self.b.emit_res(OP_I_SUB, u32_ty, &[exp, c113]);
        let c10 = k(self, 10);
        let base = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[over, c10]);
        let base = self.b.select(u32_ty, normal, base, c0);
        let kept = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[sig, shift]);
        let toward_zero = self.b.emit_res(OP_I_ADD, u32_ty, &[base, kept]);
        let unit = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[c1, shift]);
        let rest_mask = self.b.emit_res(OP_I_SUB, u32_ty, &[unit, c1]);
        let rest = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sig, rest_mask]);
        let halfway = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[unit, c1]);
        let past = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[rest, halfway]);
        let tie = self.b.emit_res(OP_I_EQUAL, bool_ty, &[rest, halfway]);
        let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[toward_zero, c1]);
        let odd = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[odd, c0]);
        let tie_up = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[tie, odd]);
        let up = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[past, tie_up]);
        let up = self.b.select(u32_ty, up, c1, c0);
        let nearest = self.b.emit_res(OP_I_ADD, u32_ty, &[toward_zero, up]);
        let c143 = k(self, 143);
        let too_big = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[exp, c143]);
        let (largest, inf) = (k(self, 0x7bff), k(self, 0x7c00));
        let toward_zero = self.b.select(u32_ty, too_big, largest, toward_zero);
        // SCALED: never a NaN or infinity; to nearest, past 65504 to 65504.
        let nearest = self.b.select(u32_ty, too_big, largest, nearest);
        let nearest = self.b.glsl(u32_ty, GLSL_U_MIN, &[nearest, largest]);
        let scaled = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, nearest]);
        // Infinities kept; a NaN keeps its sign and high payload bits, at least 1.
        let inf32 = k(self, 0x7f80_0000);
        let is_inf = self.b.emit_res(OP_I_EQUAL, bool_ty, &[abs, inf32]);
        let is_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[abs, inf32]);
        let payload = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[mant, c13]);
        let payload = self.b.glsl(u32_ty, GLSL_U_MAX, &[payload, c1]);
        let nan = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[inf, payload]);
        let float = self.b.select(u32_ty, is_inf, inf, toward_zero);
        let float = self.b.select(u32_ty, is_nan, nan, float);
        let float = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, float]);
        let is = |ctx: &mut Self, n: u32| {
            let n = ctx.b.const_u32(n);
            ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, n])
        };
        let (is_uscaled, is_sscaled, is_uint, is_sint) = (is(self, 2), is(self, 3), is(self, 4), is(self, 5));
        let is_scaled = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is_uscaled, is_sscaled]);
        let half = self.b.select(u32_ty, is_scaled, scaled, float);
        let half = self.b.select(u32_ty, is_uint, uint, half);
        self.b.select(u32_ty, is_sint, sint, half)
    }

    fn format_entry(&mut self, fmt: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let var = match self.fmt_table_var {
            Some(v) => v,
            None => {
                let entries: Vec<u32> = (0..=78).map(|f| {
                    let e = gfx10_format_entry(f);
                    self.b.const_u32(e)
                }).collect();
                let arr_ty = self.b.ty_array(u32_ty, 79);
                let table = self.b.const_composite(arr_ty, &entries);
                let v = self.b.local_var_init(arr_ty, table);
                self.fmt_table_var = Some(v);
                v
            }
        };
        let max = self.b.const_u32(78);
        let idx = self.b.glsl(u32_ty, GLSL_U_MIN, &[fmt, max]);
        let ptr_ty = self.b.ty_ptr(SC_FUNCTION, u32_ty);
        let ptr = self.b.access_chain(ptr_ty, var, &[idx]);
        self.b.load(u32_ty, ptr)
    }

    fn norm_maxima(&mut self, w: u32) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let ones = self.b.const_u32(u32::MAX);
        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let w1 = self.b.glsl(u32_ty, GLSL_U_MAX, &[w, c1]);
        let wm1 = self.b.emit_res(OP_I_SUB, u32_ty, &[w1, c1]);
        let u = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[ones, c0, w]);
        let s = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[ones, c0, wm1]);
        (
            self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[u]),
            self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[s]),
        )
    }

    fn norm_inverses(&mut self, w: u32) -> (u32, u32) {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let var = match self.norm_inv_var {
            Some(v) => v,
            None => {
                let entries: Vec<u32> = (0..=32u32)
                    .map(|k| {
                        let d = ((1u64 << k) - 1) as f32;
                        self.b.const_f32(1.0 / d)
                    })
                    .collect();
                let arr_ty = self.b.ty_array(f32_ty, 33);
                let table = self.b.const_composite(arr_ty, &entries);
                let v = self.b.local_var_init(arr_ty, table);
                self.norm_inv_var = Some(v);
                v
            }
        };
        let c1 = self.b.const_u32(1);
        let c32 = self.b.const_u32(32);
        let ptr_ty = self.b.ty_ptr(SC_FUNCTION, f32_ty);
        let wu = self.b.glsl(u32_ty, GLSL_U_MIN, &[w, c32]);
        let w1 = self.b.glsl(u32_ty, GLSL_U_MAX, &[wu, c1]);
        let wm1 = self.b.emit_res(OP_I_SUB, u32_ty, &[w1, c1]);
        let up = self.b.access_chain(ptr_ty, var, &[wu]);
        let sp = self.b.access_chain(ptr_ty, var, &[wm1]);
        (self.b.load(f32_ty, up), self.b.load(f32_ty, sp))
    }

    fn norm_divide(&mut self, value: u32, max: u32, inv: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let q = self.b.emit_res(OP_F_MUL, f32_ty, &[value, inv]);
        let nq = self.b.emit_res(OP_F_NEGATE, f32_ty, &[q]);
        let r = self.b.glsl(f32_ty, GLSL_FMA, &[nq, max, value]);
        self.b.glsl(f32_ty, GLSL_FMA, &[r, inv, q])
    }

    /// RDNA2 normalized typed stores round the exact product once, ties away from zero: the rounded estimate picks the pair of integers,
    /// and the FMA compares the unrounded product to the exact midpoint, without Float64.
    fn norm_store(&mut self, value: u32, bound: u32, scale: u32) -> u32 {
        let (f32_ty, u32_ty, bool_ty) = (self.b.ty_f32(), self.b.ty_u32(), self.b.ty_bool());
        let zero = self.b.const_f32(0.0);
        let one = self.b.const_f32(1.0);
        let half = self.b.const_f32(0.5);
        let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[value]);
        let finite_or_inf = self.b.select(f32_ty, nan, zero, value);
        let clamped = self.b.glsl(f32_ty, GLSL_F_CLAMP, &[finite_or_inf, bound, one]);
        let mag = self.b.glsl(f32_ty, GLSL_F_ABS, &[clamped]);
        let estimate = self.b.emit_res(OP_F_MUL, f32_ty, &[mag, scale]);
        let lo = self.b.glsl(f32_ty, GLSL_FLOOR, &[estimate]);
        let mid = self.b.emit_res(OP_F_ADD, f32_ty, &[lo, half]);
        let neg_mid = self.b.emit_res(OP_F_NEGATE, f32_ty, &[mid]);
        let side = self.b.glsl(f32_ty, GLSL_FMA, &[mag, scale, neg_mid]);
        let up = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[side, zero]);
        let base = self.b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[lo]);
        let zero_u = self.b.const_u32(0);
        let one_u = self.b.const_u32(1);
        let add = self.b.select(u32_ty, up, one_u, zero_u);
        let rounded = self.b.emit_res(OP_I_ADD, u32_ty, &[base, add]);
        let negative = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[clamped, zero]);
        let neg = self.b.emit_res(OP_I_SUB, u32_ty, &[zero_u, rounded]);
        self.b.select(u32_ty, negative, neg, rounded)
    }

    fn entry_field(&mut self, entry: u32, at: u32, bits: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let a = self.b.const_u32(at);
        let n = self.b.const_u32(bits);
        self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[entry, a, n])
    }

    /// Typed float loads preserve the NaN payload and signaling bit. For packed
    /// 10/11-bit channels, the caller has already shifted the bits into half layout.
    fn keep_typed_half_nan(&mut self, half: u32, widened: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let exp_mask = self.b.const_u32(0x7c00);
        let exp = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[half, exp_mask]);
        let special = self.b.emit_res(OP_I_EQUAL, bool_ty, &[exp, exp_mask]);
        let sign_mask = self.b.const_u32(0x8000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[half, sign_mask]);
        let shift = self.b.const_u32(16);
        let sign = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[sign, shift]);
        let payload_mask = self.b.const_u32(0x03ff);
        let payload = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[half, payload_mask]);
        let shift = self.b.const_u32(13);
        let payload = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[payload, shift]);
        let inf = self.b.const_u32(0x7f80_0000);
        let leading = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, inf]);
        let raw = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[leading, payload]);
        self.b.select(u32_ty, special, raw, widened)
    }

    /// What a formatted load gives out of range: zero, or one where the channel's selector is SEL_1.
    fn formatted_outside(&mut self, w3: u32, static_fmt: Option<u8>, comps: usize) -> [u32; 4] {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero32 = self.b.const_u32(0);
        let fmt = self.buffer_format(w3, static_fmt);
        let (is_int, _) = self.d16_ints(fmt);
        let one_int = self.b.const_u32(1);
        let one_float = self.b.const_u32(1.0_f32.to_bits());
        let one = self.b.select(u32_ty, is_int, one_int, one_float);
        let mut outside = [zero32; 4];
        for (c, value) in outside.iter_mut().take(comps).enumerate() {
            let selector = self.entry_field(w3, 3 * c as u32, 3);
            let explicit_one = self.b.emit_res(OP_I_EQUAL, bool_ty, &[selector, one_int]);
            *value = self.b.select(u32_ty, explicit_one, one, zero32);
        }
        outside
    }

    fn emit_formatted_load_static(&mut self, elem_va: u32, w3: u32, fmt: u8, comps: usize) -> [u32; 4] {
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let entry = gfx10_format_entry(u32::from(fmt));
        let widths: [u32; 4] = std::array::from_fn(|c| entry >> (6 * c) & 63);
        let bits: u32 = widths.iter().sum();
        let mut words = [zero; 4];
        match bits {
            8 => {
                let v = self.phys_load_u8(elem_va);
                words[0] = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v]);
            }
            16 => {
                let v = self.phys_load_u16(elem_va);
                words[0] = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v]);
            }
            32 | 64 | 96 | 128 => {
                for (w, v) in words.iter_mut().zip(self.load_words(elem_va, bits as usize / 32, false)) {
                    *w = v;
                }
            }
            _ => {}
        }
        self.decode_formatted_static(words, w3, fmt, comps)
    }

    fn decode_formatted_static(&mut self, words: [u32; 4], w3: u32, fmt: u8, comps: usize) -> [u32; 4] {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let vec2_ty = self.b.ty_vec2_f32();
        let zero = self.b.const_u32(0);
        let entry = gfx10_format_entry(u32::from(fmt));
        let widths: [u32; 4] = std::array::from_fn(|c| entry >> (6 * c) & 63);
        let nfmt = entry >> 24 & 7;
        let count = (entry >> 28 & 7) as usize;
        let is_int = nfmt == 4 || nfmt == 5;
        let one = self.b.const_u32(if is_int { 1 } else { 1.0f32.to_bits() });
        let mut channels = [zero; 4];
        let mut offset = 0u32;
        for (c, ch) in channels.iter_mut().enumerate() {
            let w = widths[c];
            if c >= count {
                *ch = if c == 3 { one } else { zero };
                offset += w;
                continue;
            }
            let word = words[(offset >> 5).min(3) as usize];
            let at = self.b.const_u32(offset & 31);
            let wc = self.b.const_u32(w);
            let as_bits = |ctx: &mut Self, f: u32| ctx.b.bitcast(u32_ty, f);
            *ch = match nfmt {
                0 | 2 => {
                    let u = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, at, wc]);
                    let f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[u]);
                    let f = if nfmt == 0 {
                        let d = ((1u64 << w) - 1) as f32;
                        let max = self.b.const_f32(d);
                        let inv = self.b.const_f32(1.0 / d);
                        self.norm_divide(f, max, inv)
                    } else {
                        f
                    };
                    as_bits(self, f)
                }
                1 | 3 => {
                    let si = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[word, at, wc]);
                    let f = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[si]);
                    let f = if nfmt == 1 {
                        let d = ((1u64 << w.max(1).saturating_sub(1)) - 1) as f32;
                        let max = self.b.const_f32(d);
                        let inv = self.b.const_f32(1.0 / d);
                        let q = self.norm_divide(f, max, inv);
                        let m1 = self.b.const_f32(-1.0);
                        self.b.glsl(f32_ty, GLSL_F_MAX, &[q, m1])
                    } else {
                        f
                    };
                    as_bits(self, f)
                }
                4 => self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, at, wc]),
                5 => self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[word, at, wc]),
                _ => {
                    let u = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, at, wc]);
                    if w == 32 {
                        u
                    } else {
                        let half = match w {
                            11 => {
                                let c4 = self.b.const_u32(4);
                                self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[u, c4])
                            }
                            10 => {
                                let c5 = self.b.const_u32(5);
                                self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[u, c5])
                            }
                            _ => u,
                        };
                        let v2 = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[half]);
                        let f = self.b.composite_extract(f32_ty, v2, 0);
                        let widened = as_bits(self, f);
                        if matches!(w, 10 | 11 | 16) { self.keep_typed_half_nan(half, widened) } else { widened }
                    }
                }
            };
            offset += w;
        }
        let uvec4_ty = self.b.ty_uvec4();
        let cvec = self.b.composite_construct(uvec4_ty, &channels);
        let c1 = self.b.const_u32(1);
        let c4 = self.b.const_u32(4);
        let three = self.b.const_u32(3);
        let mut res = [zero; 4];
        for (c, r) in res.iter_mut().enumerate().take(comps.min(4)) {
            let at = self.b.const_u32(3 * c as u32);
            let sel = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, at, three]);
            let is_one = self.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, c1]);
            let is_comp = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[sel, c4]);
            let ci = self.b.emit_res(OP_I_SUB, u32_ty, &[sel, c4]);
            let ci = self.b.glsl(u32_ty, GLSL_U_MIN, &[ci, three]);
            let picked = self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[cvec, ci]);
            let a = self.b.select(u32_ty, is_one, one, zero);
            *r = self.b.select(u32_ty, is_comp, picked, a);
        }
        res
    }

    fn emit_formatted_load(
        &mut self,
        elem_va: u32,
        w3: u32,
        static_fmt: Option<u8>,
        comps: usize,
    ) -> [u32; 4] {
        if let Some(f) = static_fmt {
            return self.emit_formatted_load_static(elem_va, w3, f, comps);
        }
        if comps == 1
            && self.harness.is_none()
            && self.space == super::task::Space::Memory
            && !self.code_space
        {
            return self.emit_formatted_load_x(elem_va, w3);
        }
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let vec2_ty = self.b.ty_vec2_f32();
        let uvec4_ty = self.b.ty_uvec4();
        let zero = self.b.const_u32(0);
        let fmt = self.buffer_format(w3, static_fmt);
        let entry = self.format_entry(fmt);
        let widths: Vec<u32> = (0..4).map(|c| self.entry_field(entry, 6 * c, 6)).collect();
        let nfmt = self.entry_field(entry, 24, 3);
        let count = self.entry_field(entry, 28, 3);
        let s01 = self.b.emit_res(OP_I_ADD, u32_ty, &[widths[0], widths[1]]);
        let s012 = self.b.emit_res(OP_I_ADD, u32_ty, &[s01, widths[2]]);
        let bits = self.b.emit_res(OP_I_ADD, u32_ty, &[s012, widths[3]]);

        let dw: Vec<u32> = if self.reads_cannot_fault() {
            // a load of each size is made, the format's own at the element and every other at
            // title address 0, the arena's start: aligned for every size and never past the element
            let u64_ty = self.b.ty_u64();
            // Rebase the whole element before splitting it into dwords.
            let shift = self.b.const_u32(3);
            let bytes = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, shift]);
            let bytes = self.b.emit_res(OP_U_CONVERT, u64_ty, &[bytes]);
            let (elem_va, _) = self.arena_offset(elem_va, bytes);
            let is = |ctx: &mut Self, size: u32| {
                let size = ctx.b.const_u32(size);
                ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[bits, size])
            };
            let [b8, b16, b32, b64, b96, b128] = [8, 16, 32, 64, 96, 128].map(|size| is(self, size));
            let from3 = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b96, b128]);
            let from2 = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b64, from3]);
            let from1 = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b32, from2]);
            let nowhere = self.b.const_u64(0);
            let (arena, _) = self.b.arena_and_size();
            let load = |ctx: &mut Self, kept: u32, k: u64, ty: u32, width: u32| {
                let own = if k == 0 {
                    elem_va
                } else {
                    let off = ctx.b.const_u64(4 * k);
                    ctx.b.emit_res(OP_I_ADD, u64_ty, &[elem_va, off])
                };
                let offset = ctx.b.select(u64_ty, kept, own, nowhere);
                let at = ctx.b.emit_res(OP_I_ADD, u64_ty, &[arena, offset]);
                let ptr = ctx.card_ptr(at, ty, width);
                ctx.memory_load(ty, ptr, width)
            };
            let u8_ty = self.b.ty_u8();
            let byte = load(self, b8, 0, u8_ty, 1);
            let byte = self.b.emit_res(OP_U_CONVERT, u32_ty, &[byte]);
            let u16_ty = self.b.ty_u16();
            let short = load(self, b16, 0, u16_ty, 2);
            let short = self.b.emit_res(OP_U_CONVERT, u32_ty, &[short]);
            let words: Vec<u32> = [from1, from2, from3, b128]
                .into_iter()
                .enumerate()
                .map(|(k, kept)| load(self, kept, k as u64, u32_ty, 4))
                .collect();
            let first = self.b.select(u32_ty, from1, words[0], zero);
            let first = self.b.select(u32_ty, b16, short, first);
            let first = self.b.select(u32_ty, b8, byte, first);
            vec![
                first,
                self.b.select(u32_ty, from2, words[1], zero),
                self.b.select(u32_ty, from3, words[2], zero),
                self.b.select(u32_ty, b128, words[3], zero),
            ]
        } else {
            let l8 = self.b.alloc_id();
            let l16 = self.b.alloc_id();
            let l32 = self.b.alloc_id();
            let l64 = self.b.alloc_id();
            let l96 = self.b.alloc_id();
            let l128 = self.b.alloc_id();
            let none = self.b.alloc_id();
            let merge = self.b.alloc_id();
            self.b.selection_merge(merge);
            self.b.switch(bits, none, &[(8, l8), (16, l16), (32, l32), (64, l64), (96, l96), (128, l128)]);
            let mut arm_vals: Vec<([u32; 4], u32)> = Vec::with_capacity(7);

            self.b.label(l8);
            let v8 = self.phys_load_u8(elem_va);
            let v8 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v8]);
            arm_vals.push(([v8, zero, zero, zero], self.b.current_label()));
            self.b.branch(merge);

            self.b.label(l16);
            let v16 = self.phys_load_u16(elem_va);
            let v16 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v16]);
            arm_vals.push(([v16, zero, zero, zero], self.b.current_label()));
            self.b.branch(merge);

            for (lbl, n) in [(l32, 1usize), (l64, 2), (l96, 3), (l128, 4)] {
                self.b.label(lbl);
                let mut vals = [zero; 4];
                for (d, v) in self.load_words(elem_va, n, false).into_iter().enumerate() {
                    vals[d] = v;
                }
                arm_vals.push((vals, self.b.current_label()));
                self.b.branch(merge);
            }
            self.b.label(none);
            arm_vals.push(([zero; 4], none));
            self.b.branch(merge);
            self.b.label(merge);
            self.invalidate_cache();
            (0..4)
                .map(|d| {
                    let incoming: Vec<(u32, u32)> =
                        arm_vals.iter().map(|&(vals, lbl)| (vals[d], lbl)).collect();
                    self.b.phi(u32_ty, &incoming)
                })
                .collect()
        };
        let dvec = self.b.composite_construct(uvec4_ty, &dw);

        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c4 = self.b.const_u32(4);
        let c5 = self.b.const_u32(5);
        let c6 = self.b.const_u32(6);
        let c10 = self.b.const_u32(10);
        let c11 = self.b.const_u32(11);
        let c31 = self.b.const_u32(31);
        let c32 = self.b.const_u32(32);
        let one_f = self.b.const_u32(1.0f32.to_bits());
        let is_int = {
            let ge4 = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[nfmt, c4]);
            let lt6 = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[nfmt, c6]);
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[ge4, lt6])
        };
        let one = self.b.select(u32_ty, is_int, c1, one_f);
        let nfmt_is = |ctx: &mut Self, k: u32| {
            let kc = ctx.b.const_u32(k);
            ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, kc])
        };
        let is_unorm = nfmt_is(self, 0);
        let is_snorm = nfmt_is(self, 1);
        let is_sscaled = nfmt_is(self, 3);
        let is_sint = nfmt_is(self, 5);
        let signed = {
            let a = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is_snorm, is_sscaled]);
            self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[a, is_sint])
        };
        let is_num = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[nfmt, c4]);
        let is_float = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[nfmt, c6]);
        let decode = |ctx: &mut Self, w: u32, offset: u32| -> u32 {
            let idx = ctx.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[offset, c5]);
            let three = ctx.b.const_u32(3);
            let idx = ctx.b.glsl(u32_ty, GLSL_U_MIN, &[idx, three]);
            let word = ctx.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[dvec, idx]);
            let bit = ctx.b.emit_res(OP_BITWISE_AND, u32_ty, &[offset, c31]);
            let u = ctx.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, bit, w]);
            let si = ctx.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[word, bit, w]);
            let ival = ctx.b.select(u32_ty, signed, si, u);
            let uf = ctx.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[u]);
            let sf = ctx.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[si]);
            let conv = ctx.b.select(f32_ty, signed, sf, uf);
            let (umax, smax) = ctx.norm_maxima(w);
            let one_float = ctx.b.const_f32(1.0);
            let divisor = ctx.b.select(f32_ty, is_snorm, smax, one_float);
            let divisor = ctx.b.select(f32_ty, is_unorm, umax, divisor);
            let (uinv, sinv) = ctx.norm_inverses(w);
            let inverse = ctx.b.select(f32_ty, is_snorm, sinv, one_float);
            let inverse = ctx.b.select(f32_ty, is_unorm, uinv, inverse);
            let scaled = ctx.norm_divide(conv, divisor, inverse);
            let m1 = ctx.b.const_f32(-1.0);
            let clamped = ctx.b.glsl(f32_ty, GLSL_F_MAX, &[scaled, m1]);
            let norm = ctx.b.select(f32_ty, is_snorm, clamped, scaled);
            let half_bits = {
                let is11 = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c11]);
                let is10 = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c10]);
                let sh11 = ctx.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[u, c4]);
                let sh10 = ctx.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[u, c5]);
                let a = ctx.b.select(u32_ty, is10, sh10, u);
                ctx.b.select(u32_ty, is11, sh11, a)
            };
            let small_float = {
                let v2 = ctx.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[half_bits]);
                let f = ctx.b.composite_extract(f32_ty, v2, 0);
                let widened = ctx.b.bitcast(u32_ty, f);
                ctx.keep_typed_half_nan(half_bits, widened)
            };
            let is32 = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c32]);
            let float = ctx.b.select(u32_ty, is32, u, small_float);
            let norm_bits = ctx.b.bitcast(u32_ty, norm);
            let v = ctx.b.select(u32_ty, is_int, ival, float);
            let v = ctx.b.select(u32_ty, is_float, float, v);
            ctx.b.select(u32_ty, is_num, norm_bits, v)
        };
        let channel_sel = |ctx: &mut Self, c: usize| {
            let at = ctx.b.const_u32(3 * c as u32);
            let three = ctx.b.const_u32(3);
            let sel = ctx.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, at, three]);
            let is_one = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, c1]);
            let is_comp = ctx.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[sel, c4]);
            let ci = ctx.b.emit_res(OP_I_SUB, u32_ty, &[sel, c4]);
            let ci = ctx.b.glsl(u32_ty, GLSL_U_MIN, &[ci, three]);
            let a = ctx.b.select(u32_ty, is_one, one, zero);
            (ci, is_comp, a)
        };
        let mut res = [zero; 4];
        if comps < 4 {
            // each result decodes only the channel its selector picks, at that channel's width and offset
            let wvec = self.b.composite_construct(uvec4_ty, &[widths[0], widths[1], widths[2], widths[3]]);
            let ovec = self.b.composite_construct(uvec4_ty, &[c0, widths[0], s01, s012]);
            for (c, r) in res.iter_mut().enumerate().take(comps) {
                let (ci, is_comp, a) = channel_sel(self, c);
                let w = self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[wvec, ci]);
                let offset = self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[ovec, ci]);
                let v = decode(self, w, offset);
                let present = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[ci, count]);
                let three = self.b.const_u32(3);
                let last = self.b.emit_res(OP_I_EQUAL, bool_ty, &[ci, three]);
                let missing = self.b.select(u32_ty, last, one, zero);
                let picked = self.b.select(u32_ty, present, v, missing);
                *r = self.b.select(u32_ty, is_comp, picked, a);
            }
            return res;
        }
        let mut offset = c0;
        let mut channels = [zero; 4];
        for c in 0..4usize {
            let w = widths[c];
            let v = decode(self, w, offset);
            let cc = self.b.const_u32(c as u32);
            let present = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[cc, count]);
            let missing = if c == 3 { one } else { zero };
            channels[c] = self.b.select(u32_ty, present, v, missing);
            offset = self.b.emit_res(OP_I_ADD, u32_ty, &[offset, w]);
        }
        let cvec = self.b.composite_construct(uvec4_ty, &channels);
        for (c, r) in res.iter_mut().enumerate() {
            let (ci, is_comp, a) = channel_sel(self, c);
            let picked = self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[cvec, ci]);
            *r = self.b.select(u32_ty, is_comp, picked, a);
        }
        res
    }

    /// Outlined 1-component (`buffer_load_format_x` / `_d16_x`) dynamic formatted load in title
    /// memory: selects the requested channel from `w3[2:0]` before loading and decoding,
    /// collapsing the 7-way multi-word switch + 4-channel decode to a 3-way single-scalar load
    /// (`8` / `16` / `32..=128`) + 1-channel decode inside a shared module helper function.
    fn emit_formatted_load_x(&mut self, elem_va: u32, w3: u32) -> [u32; 4] {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let zero = self.b.const_u32(0);
        let slot = usize::from(self.coherent);
        let f = match self.formatted_load_x_fn[slot] {
            Some(f) => f,
            None => {
                let saved_cache = std::mem::take(&mut self.cache);
                let saved_fmt_table = self.fmt_table_var.take();
                let saved_norm_inv = self.norm_inv_var.take();
                let (state, params) = self.b.begin_helper_function(
                    if self.coherent { "formatted load x coherent" } else { "formatted load x" },
                    u32_ty,
                    &[u64_ty, u32_ty],
                    FUNC_CONTROL_NONE,
                );
                let x = self.emit_formatted_load_x_body(params[0], params[1]);
                self.b.ret_val(x);
                let f = self.b.end_helper_function(state);
                self.b.name(
                    f,
                    if self.coherent {
                        "formatted_load_x_coherent"
                    } else {
                        "formatted_load_x"
                    },
                );
                self.cache = saved_cache;
                self.fmt_table_var = saved_fmt_table;
                self.norm_inv_var = saved_norm_inv;
                self.formatted_load_x_fn[slot] = Some(f);
                f
            }
        };
        let x = self.b.func_call(u32_ty, f, &[elem_va, w3]);
        [x, zero, zero, zero]
    }

    fn emit_formatted_load_x_body(&mut self, elem_va: u32, w3: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let vec2_ty = self.b.ty_vec2_f32();
        let uvec4_ty = self.b.ty_uvec4();
        let zero = self.b.const_u32(0);
        let fmt = self.buffer_format(w3, None);
        let entry = self.format_entry(fmt);
        let widths: [u32; 4] = std::array::from_fn(|c| self.entry_field(entry, 6 * c as u32, 6));
        let nfmt = self.entry_field(entry, 24, 3);
        let count = self.entry_field(entry, 28, 3);
        let s01 = self.b.emit_res(OP_I_ADD, u32_ty, &[widths[0], widths[1]]);
        let s012 = self.b.emit_res(OP_I_ADD, u32_ty, &[s01, widths[2]]);
        let bits = self.b.emit_res(OP_I_ADD, u32_ty, &[s012, widths[3]]);

        let c1 = self.b.const_u32(1);
        let c2 = self.b.const_u32(2);
        let c3 = self.b.const_u32(3);
        let c4 = self.b.const_u32(4);
        let c5 = self.b.const_u32(5);
        let c6 = self.b.const_u32(6);
        let c10 = self.b.const_u32(10);
        let c11 = self.b.const_u32(11);
        let c31 = self.b.const_u32(31);
        let c32 = self.b.const_u32(32);

        let sel = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[w3, zero, c3]);
        let is_one = self.b.emit_res(OP_I_EQUAL, bool_ty, &[sel, c1]);
        let is_comp = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[sel, c4]);
        let ci_raw = self.b.emit_res(OP_I_SUB, u32_ty, &[sel, c4]);
        let ci = self.b.glsl(u32_ty, GLSL_U_MIN, &[ci_raw, c3]);
        let in_count = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[ci, count]);
        let need_load = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_comp, in_count]);

        let wvec = self.b.composite_construct(uvec4_ty, &widths);
        let ovec = self.b.composite_construct(uvec4_ty, &[zero, widths[0], s01, s012]);
        let w = self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[wvec, ci]);
        let offset = self.b.emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[ovec, ci]);

        // Every GFX10 format packs each channel strictly inside a single 32-bit word, so a
        // 1-component load only ever needs the single byte / halfword / dword containing `offset`.
        let load_bits = self.b.select(u32_ty, need_load, bits, zero);
        let word = if self.reads_cannot_fault() {
            // Rebase the whole element once against `bits / 8`; inactive sizes read title
            // address 0 (aligned for every size) so the helper stays a single basic block.
            let elem_bytes32 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, c3]);
            let elem_bytes64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[elem_bytes32]);
            let (elem_off, _) = self.arena_offset(elem_va, elem_bytes64);
            let (arena, _) = self.b.arena_and_size();
            let nowhere = self.b.const_u64(0);
            let c8 = self.b.const_u32(8);
            let c16 = self.b.const_u32(16);
            let b8 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[load_bits, c8]);
            let b16 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[load_bits, c16]);
            let b32 = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[load_bits, c32]);
            let u8_ty = self.b.ty_u8();
            let u16_ty = self.b.ty_u16();
            let load_at = |ctx: &mut Self, kept: u32, own: u32, ty: u32, width: u32| {
                let off = ctx.b.select(u64_ty, kept, own, nowhere);
                let at = ctx.b.emit_res(OP_I_ADD, u64_ty, &[arena, off]);
                let ptr = ctx.card_ptr(at, ty, width);
                ctx.memory_load(ty, ptr, width)
            };
            let v8_raw = load_at(self, b8, elem_off, u8_ty, 1);
            let v8 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v8_raw]);
            let v16_raw = load_at(self, b16, elem_off, u16_ty, 2);
            let v16 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v16_raw]);
            let word_idx = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[offset, c5]);
            let byte_off = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[word_idx, c2]);
            let byte_off64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[byte_off]);
            let word_off = self.b.emit_res(OP_I_ADD, u64_ty, &[elem_off, byte_off64]);
            let v32 = load_at(self, b32, word_off, u32_ty, 4);
            let w = self.b.select(u32_ty, b32, v32, zero);
            let w = self.b.select(u32_ty, b16, v16, w);
            self.b.select(u32_ty, b8, v8, w)
        } else {
            let l8 = self.b.alloc_id();
            let l16 = self.b.alloc_id();
            let l32 = self.b.alloc_id();
            let none = self.b.alloc_id();
            let merge = self.b.alloc_id();
            self.b.selection_merge(merge);
            self.b.switch(
                load_bits,
                none,
                &[(8, l8), (16, l16), (32, l32), (64, l32), (96, l32), (128, l32)],
            );
            self.b.label(l8);
            let v8_raw = self.phys_load_u8(elem_va);
            let v8 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v8_raw]);
            let l8_end = self.b.current_label();
            self.b.branch(merge);

            self.b.label(l16);
            let v16_raw = self.phys_load_u16(elem_va);
            let v16 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[v16_raw]);
            let l16_end = self.b.current_label();
            self.b.branch(merge);

            self.b.label(l32);
            // Rebase `elem_va` once against the full element width (`bits / 8`), matching
            // `load_words`'s whole-element span check, then index the selected 32-bit word.
            let elem_bytes32 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, c3]);
            let elem_bytes64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[elem_bytes32]);
            let rebased_elem = self.title_va_bytes(elem_va, elem_bytes64);
            let word_idx = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[offset, c5]);
            let byte_off = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[word_idx, c2]);
            let byte_off64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[byte_off]);
            let word_va = self.b.emit_res(OP_I_ADD, u64_ty, &[rebased_elem, byte_off64]);
            let ptr = self.card_ptr(word_va, u32_ty, 4);
            let v32 = self.memory_load(u32_ty, ptr, 4);
            let l32_end = self.b.current_label();
            self.b.branch(merge);

            self.b.label(none);
            self.b.branch(merge);

            self.b.label(merge);
            self.invalidate_cache();
            self.b
                .phi(u32_ty, &[(v8, l8_end), (v16, l16_end), (v32, l32_end), (zero, none)])
        };

        let one_f = self.b.const_u32(1.0f32.to_bits());
        let is_int = {
            let ge4 = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[nfmt, c4]);
            let lt6 = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[nfmt, c6]);
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[ge4, lt6])
        };
        let one = self.b.select(u32_ty, is_int, c1, one_f);
        let nfmt_is = |ctx: &mut Self, k: u32| {
            let kc = ctx.b.const_u32(k);
            ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, kc])
        };
        let is_unorm = nfmt_is(self, 0);
        let is_snorm = nfmt_is(self, 1);
        let is_sscaled = nfmt_is(self, 3);
        let is_sint = nfmt_is(self, 5);
        let signed = {
            let a = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is_snorm, is_sscaled]);
            self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[a, is_sint])
        };
        let is_num = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[nfmt, c4]);

        let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[offset, c31]);
        let u = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, bit, w]);
        let si = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[word, bit, w]);
        let ival = self.b.select(u32_ty, signed, si, u);
        let uf = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[u]);
        let sf = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[si]);
        let conv = self.b.select(f32_ty, signed, sf, uf);
        let (umax, smax) = self.norm_maxima(w);
        let one_float = self.b.const_f32(1.0);
        let divisor = self.b.select(f32_ty, is_snorm, smax, one_float);
        let divisor = self.b.select(f32_ty, is_unorm, umax, divisor);
        let (uinv, sinv) = self.norm_inverses(w);
        let inverse = self.b.select(f32_ty, is_snorm, sinv, one_float);
        let inverse = self.b.select(f32_ty, is_unorm, uinv, inverse);
        let scaled = self.norm_divide(conv, divisor, inverse);
        let m1 = self.b.const_f32(-1.0);
        let clamped = self.b.glsl(f32_ty, GLSL_F_MAX, &[scaled, m1]);
        let norm = self.b.select(f32_ty, is_snorm, clamped, scaled);
        let half_bits = {
            let is11 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c11]);
            let is10 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c10]);
            let sh11 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[u, c4]);
            let sh10 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[u, c5]);
            let a = self.b.select(u32_ty, is10, sh10, u);
            self.b.select(u32_ty, is11, sh11, a)
        };
        let small_float = {
            let v2 = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[half_bits]);
            let f = self.b.composite_extract(f32_ty, v2, 0);
            let widened = self.b.bitcast(u32_ty, f);
            self.keep_typed_half_nan(half_bits, widened)
        };
        let is32 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c32]);
        let float = self.b.select(u32_ty, is32, u, small_float);
        let norm_bits = self.b.bitcast(u32_ty, norm);
        let v = self.b.select(u32_ty, is_int, ival, float);
        let v = self.b.select(u32_ty, is_num, norm_bits, v);

        let is_w = self.b.emit_res(OP_I_EQUAL, bool_ty, &[ci, c3]);
        let missing = self.b.select(u32_ty, is_w, one, zero);
        let picked = self.b.select(u32_ty, in_count, v, missing);
        let const_val = self.b.select(u32_ty, is_one, one, zero);
        self.b.select(u32_ty, is_comp, picked, const_val)
    }

    fn emit_formatted_store(
        &mut self,
        elem_va: u32,
        w3: u32,
        static_fmt: Option<u8>,
        vals: &[u32; 4],
        comps: usize,
        raw_halves: Option<[u32; 4]>,
    ) {
        let u32_ty = self.b.ty_u32();
        let u8_ty = self.b.ty_u8();
        let u16_ty = self.b.ty_u16();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let fmt = self.buffer_format(w3, static_fmt);
        let entry = self.format_entry(fmt);
        let widths: Vec<u32> = (0..4).map(|c| self.entry_field(entry, 6 * c, 6)).collect();
        let nfmt = self.entry_field(entry, 24, 3);
        let s01 = self.b.emit_res(OP_I_ADD, u32_ty, &[widths[0], widths[1]]);
        let s012 = self.b.emit_res(OP_I_ADD, u32_ty, &[s01, widths[2]]);
        let bits = self.b.emit_res(OP_I_ADD, u32_ty, &[s012, widths[3]]);
        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c4 = self.b.const_u32(4);
        let c5 = self.b.const_u32(5);
        let c10 = self.b.const_u32(10);
        let c11 = self.b.const_u32(11);
        let c31 = self.b.const_u32(31);
        let c32 = self.b.const_u32(32);
        let dvars: Vec<u32> = (0..4).map(|_| self.b.temp_var(u32_ty, zero)).collect();
        let mut offset = c0;
        for c in 0..4usize {
            let w = widths[c];
            let given = if c < comps { vals[c] } else { zero };
            let f = self.b.bitcast(f32_ty, given);
            let (umax, smax) = self.norm_maxima(w);
            let z = self.b.const_f32(0.0);
            let m1 = self.b.const_f32(-1.0);
            // USCALED stores as UNORM and SSCALED as SNORM: the odd number formats below 4 are signed.
            // Measured on RDNA2 (GFX1036, 16_USCALED and 16_SSCALED) and on an RX 9070 XT.
            let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[nfmt, c1]);
            let signed_norm = self.b.emit_res(OP_I_EQUAL, bool_ty, &[odd, c1]);
            let bound = self.b.select(f32_ty, signed_norm, m1, z);
            let scale = self.b.select(f32_ty, signed_norm, smax, umax);
            let norm = self.norm_store(f, bound, scale);
            // A narrow FLOAT channel rounds toward zero (`v_cvt_pkrtz_f16_f32`) and keeps a NaN's sign and high payload bits, at least 1 (RDNA2, RX 9070 XT);
            // packed 10/11-bit channels have no sign: a negative value, -0 and -Inf included, stores as 0.
            let rtz = self.half_bits_toward_zero(f);
            let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[f]);
            let c23 = self.b.const_u32(23);
            let mantissa = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[given, c0, c23]);
            let nan_of = |ctx: &mut Self, keep: u32, exponent: u32| {
                let at = ctx.b.const_u32(23 - keep);
                let high = ctx.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[mantissa, at]);
                let payload = ctx.b.glsl(u32_ty, GLSL_U_MAX, &[high, c1]);
                let exponent = ctx.b.const_u32(exponent);
                ctx.b.emit_res(OP_BITWISE_OR, u32_ty, &[exponent, payload])
            };
            let half = {
                let c16 = self.b.const_u32(16);
                let sign_bit = self.b.const_u32(0x8000);
                let high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[given, c16]);
                let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[high, sign_bit]);
                let quiet = nan_of(self, 10, 0x7c00);
                let kept = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, quiet]);
                self.b.select(u32_ty, nan, kept, rtz)
            };
            let small = {
                let is11 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c11]);
                let is10 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c10]);
                let s11 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[rtz, c4]);
                let s10 = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[rtz, c5]);
                let n11 = nan_of(self, 6, 0x7c0);
                let n10 = nan_of(self, 5, 0x3e0);
                let s11 = self.b.select(u32_ty, nan, n11, s11);
                let s10 = self.b.select(u32_ty, nan, n10, s10);
                let packed = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[is10, is11]);
                let negative = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[given, c31]);
                let negative = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[negative, c0]);
                let not_nan = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[nan]);
                let negative = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[negative, not_nan]);
                let to_zero = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[packed, negative]);
                let a = self.b.select(u32_ty, is10, s10, half);
                let a = self.b.select(u32_ty, is11, s11, a);
                self.b.select(u32_ty, to_zero, c0, a)
            };
            let is32 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c32]);
            let narrow = if let Some(raw) = raw_halves {
                let c16 = self.b.const_u32(16);
                let is16 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, c16]);
                self.b.select(u32_ty, is16, raw[c], small)
            } else {
                small
            };
            let float = self.b.select(u32_ty, is32, given, narrow);
            let ones = self.b.const_u32(u32::MAX);
            let umax = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[ones, zero, w]);
            let uint = self.b.glsl(u32_ty, GLSL_U_MIN, &[given, umax]);
            let smax = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[umax, c1]);
            let smin = self.b.emit_res(OP_NOT, u32_ty, &[smax]);
            let sint = self.b.glsl(u32_ty, GLSL_S_CLAMP, &[given, smin, smax]);
            let opts = [norm, norm, norm, norm, uint, sint, float];
            let mut raw = opts[6];
            for k in (0..6u32).rev() {
                let kc = self.b.const_u32(k);
                let is = self.b.emit_res(OP_I_EQUAL, bool_ty, &[nfmt, kc]);
                raw = self.b.select(u32_ty, is, opts[k as usize], raw);
            }
            let idx = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[offset, c5]);
            let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[offset, c31]);
            let has = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[w, c0]);
            for (d, &dvar) in dvars.iter().enumerate() {
                let dc = self.b.const_u32(d as u32);
                let here = self.b.emit_res(OP_I_EQUAL, bool_ty, &[idx, dc]);
                let here = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[here, has]);
                let old = self.b.load(u32_ty, dvar);
                let ins = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[old, raw, bit, w]);
                let new = self.b.select(u32_ty, here, ins, old);
                self.b.store(dvar, new);
            }
            offset = self.b.emit_res(OP_I_ADD, u32_ty, &[offset, w]);
        }
        let dw: Vec<u32> = dvars.iter().map(|&v| self.b.load(u32_ty, v)).collect();
        let l8 = self.b.alloc_id();
        let l16 = self.b.alloc_id();
        let l32 = self.b.alloc_id();
        let l64 = self.b.alloc_id();
        let l96 = self.b.alloc_id();
        let l128 = self.b.alloc_id();
        let none = self.b.alloc_id();
        let merge = self.b.alloc_id();
        self.b.selection_merge(merge);
        self.b.switch(bits, none, &[(8, l8), (16, l16), (32, l32), (64, l64), (96, l96), (128, l128)]);
        self.b.label(l8);
        let b0 = self.b.emit_res(OP_U_CONVERT, u8_ty, &[dw[0]]);
        self.phys_store_u8(elem_va, b0);
        self.b.branch(merge);
        self.b.label(l16);
        let h0 = self.b.emit_res(OP_U_CONVERT, u16_ty, &[dw[0]]);
        self.phys_store_u16(elem_va, h0);
        self.b.branch(merge);
        for (lbl, n) in [(l32, 1u64), (l64, 2), (l96, 3), (l128, 4)] {
            self.b.label(lbl);
            self.store_words(elem_va, &dw[..n as usize]);
            self.b.branch(merge);
        }
        self.b.label(none);
        self.b.branch(merge);
        self.b.label(merge);
        self.invalidate_cache();
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_flat(
        &mut self,
        inst: &Instruction,
        name: &str,
        dst: Option<Operand>,
        addr: Option<Operand>,
        data: Option<Operand>,
        saddr: Option<Operand>,
        offset: i16,
        _lds: bool,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();

        if inst.encoding == Encoding::Scratch || name.starts_with("scratch_") {
            let voff = match addr {
                Some(op) => self.read_op_u32(&op),
                None => self.b.const_u32(0),
            };
            let soff = match saddr {
                Some(Operand::Scalar { code, .. }) if code != NULL && code != 127 => {
                    self.read_sgpr(code)
                }
                _ => self.b.const_u32(0),
            };
            let imm = self.b.const_u32(i32::from(offset) as u32);
            let a1 = self.b.emit_res(OP_I_ADD, u32_ty, &[voff, soff]);
            let byte_off = self.b.emit_res(OP_I_ADD, u32_ty, &[a1, imm]);

            if name.contains("_store_") {
                if let Some(Operand::Vector { reg, dwords }) = data {
                    let count = mem_dword_count(name, dwords);
                    for k in 0..count {
                        let k_off = self.b.const_u32(u32::from(k) * 4);
                        let off_k = self.b.emit_res(OP_I_ADD, u32_ty, &[byte_off, k_off]);
                        let val = self.read_vgpr(reg.saturating_add(k));
                        self.emit_guarded(|ctx| {
                            let ptr = ctx.scratch_elem_ptr(off_k);
                            ctx.b.store(ptr, val);
                        });
                    }
                }
            } else if let Some(Operand::Vector { reg, dwords }) = dst {
                let count = mem_dword_count(name, dwords);
                for k in 0..count {
                    let k_off = self.b.const_u32(u32::from(k) * 4);
                    let off_k = self.b.emit_res(OP_I_ADD, u32_ty, &[byte_off, k_off]);
                    let ptr = self.scratch_elem_ptr(off_k);
                    let val = self.b.load(u32_ty, ptr);
                    self.write_vgpr(reg.saturating_add(k), val);
                }
            }
            return Ok(());
        }

        let base_va = match saddr {
            Some(Operand::Scalar { code, .. }) if code != NULL && code != 127 => {
                let s64 = self.read_sgpr64(code);
                let voff32 = match addr {
                    Some(op) => self.read_op_u32(&op),
                    None => self.b.const_u32(0),
                };
                let voff64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[voff32]);
                self.b.emit_res(OP_I_ADD, u64_ty, &[s64, voff64])
            }
            _ => {
                match addr {
                    Some(op) => self.read_op_u64(&op),
                    None => self.b.const_u64(0),
                }
            }
        };
        let imm64 = self.b.const_u64(i64::from(offset) as u64);
        let elem_va = self.b.emit_res(OP_I_ADD, u64_ty, &[base_va, imm64]);
        let active = self.exec_active();

        if name.contains("_atomic_") {
            let data_reg = match data {
                Some(Operand::Vector { reg, .. }) => reg,
                _ => 0,
            };
            let dst_reg = match dst {
                Some(Operand::Vector { reg, .. }) => Some(reg),
                _ => None,
            };
            let dwords = data.map_or(1, |o| match o {
                Operand::Vector { dwords, .. } => dwords,
                _ => 1,
            });
            self.lower_flat_atomic(name, active, elem_va, data_reg, dst_reg, dwords)?;
        } else if name.contains("_store_") {
            if let Some(Operand::Vector { reg, dwords }) = data {
                self.lower_phys_store_guarded(name, active, elem_va, reg, dwords, None)?;
            }
        } else if let Some(Operand::Vector { reg, dwords }) = dst {
            self.lower_phys_load_guarded(name, active, elem_va, reg, dwords, None)?;
        }
        Ok(())
    }

    fn lower_phys_load_guarded(
        &mut self,
        name: &str,
        cond: u32,
        elem_va: u32,
        dst_reg: u8,
        dwords: u8,
        ranges: Option<(Bounds, &[u64])>,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let zero = self.b.const_u32(0);

        let count = mem_dword_count(name, dwords) as usize;
        let is_d16_hi = name.ends_with("_d16_hi");
        let is_d16 = name.contains("_d16");

        let loaded_vals: Vec<u32> = if self.reads_cannot_fault() {
            self.phys_load_selected(name, cond, elem_va, count, ranges)
        } else {
            let merge_lbl = self.b.alloc_id();
            if ranges.is_some_and(|(_, ends)| ends.len() > 1) {
                let whole = self.guard(cond, ranges, count - 1);
                let wide_lbl = self.b.alloc_id();
                let parts_lbl = self.b.alloc_id();
                self.b.selection_merge(merge_lbl);
                self.b.branch_cond(whole, wide_lbl, parts_lbl);
                self.b.label(wide_lbl);
                self.invalidate_cache();
                let wide_vals = self.load_words(elem_va, count, false);
                let wide_end = self.b.current_label();
                self.b.branch(merge_lbl);
                self.b.label(parts_lbl);
                self.invalidate_cache();
                let first = self.guard(cond, ranges, 0);
                let parts_entry = self.b.current_label();
                let in_lbl = self.b.alloc_id();
                let parts_done = self.b.alloc_id();
                self.b.selection_merge(parts_done);
                self.b.branch_cond(first, in_lbl, parts_done);
                self.b.label(in_lbl);
                self.invalidate_cache();
                let mut in_vals = Vec::with_capacity(count);
                for k in 0..count {
                    let off = self.b.const_u64(k as u64 * 4);
                    let va = self.b.emit_res(OP_I_ADD, u64_ty, &[elem_va, off]);
                    if k == 0 {
                        in_vals.push(self.phys_load_u32(va));
                        continue;
                    }
                    let fits = self.guard(cond, ranges, k);
                    let before_k = self.b.current_label();
                    let then_lbl = self.b.alloc_id();
                    let next_lbl = self.b.alloc_id();
                    self.b.selection_merge(next_lbl);
                    self.b.branch_cond(fits, then_lbl, next_lbl);
                    self.b.label(then_lbl);
                    let v = self.phys_load_u32(va);
                    let then_end = self.b.current_label();
                    self.b.branch(next_lbl);
                    self.b.label(next_lbl);
                    in_vals.push(self.b.phi(u32_ty, &[(v, then_end), (zero, before_k)]));
                }
                let in_end = self.b.current_label();
                self.b.branch(parts_done);
                self.b.label(parts_done);
                let parts_vals: Vec<u32> = in_vals
                    .into_iter()
                    .map(|iv| self.b.phi(u32_ty, &[(iv, in_end), (zero, parts_entry)]))
                    .collect();
                self.b.branch(merge_lbl);
                self.b.label(merge_lbl);
                self.invalidate_cache();
                wide_vals
                    .into_iter()
                    .zip(parts_vals)
                    .map(|(wv, pv)| self.b.phi(u32_ty, &[(wv, wide_end), (pv, parts_done)]))
                    .collect()
            } else {
                let first = self.guard(cond, ranges, 0);
                let before_lbl = self.b.current_label();
                let then_lbl = self.b.alloc_id();
                self.b.selection_merge(merge_lbl);
                self.b.branch_cond(first, then_lbl, merge_lbl);
                self.b.label(then_lbl);
                self.invalidate_cache();
                let then_vals: Vec<u32> = if name.contains("_ubyte") {
                    let b0 = self.phys_load_u8(elem_va);
                    vec![self.b.emit_res(OP_U_CONVERT, u32_ty, &[b0])]
                } else if name.contains("_sbyte") {
                    let b0 = self.phys_load_u8(elem_va);
                    vec![self.b.emit_res(OP_S_CONVERT, u32_ty, &[b0])]
                } else if name.contains("_ushort") || name.contains("_short_d16") {
                    let h0 = self.phys_load_u16(elem_va);
                    vec![self.b.emit_res(OP_U_CONVERT, u32_ty, &[h0])]
                } else if name.contains("_sshort") {
                    let h0 = self.phys_load_u16(elem_va);
                    vec![self.b.emit_res(OP_S_CONVERT, u32_ty, &[h0])]
                } else {
                    self.load_words(elem_va, count, false)
                };
                let then_end = self.b.current_label();
                self.b.branch(merge_lbl);
                self.b.label(merge_lbl);
                self.invalidate_cache();
                let mut loaded: Vec<u32> = then_vals
                    .into_iter()
                    .map(|tv| self.b.phi(u32_ty, &[(tv, then_end), (zero, before_lbl)]))
                    .collect();
                loaded.resize(count, zero);
                loaded
            }
        };

        if is_d16 {
            let v = loaded_vals[0];
            let old = self.read_vgpr(dst_reg);
            let m16 = self.b.const_u32(0xFFFF);
            let c16 = self.b.const_u32(16);
            let v16 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[v, m16]);
            let packed = if is_d16_hi {
                let old_lo = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, m16]);
                let hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v16, c16]);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[old_lo, hi])
            } else {
                let mask_hi = self.b.const_u32(0xFFFF_0000);
                let old_hi = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, mask_hi]);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[old_hi, v16])
            };
            self.write_vgpr(dst_reg, packed);
        } else {
            for (k, &v) in loaded_vals.iter().enumerate() {
                self.write_vgpr(dst_reg.saturating_add(k as u8), v);
            }
        }
        Ok(())
    }

    /// The words `lower_phys_load_guarded` loads, read whatever the guard says and kept where it
    /// holds: zero elsewhere, as the branches leave them.
    fn phys_load_selected(
        &mut self,
        name: &str,
        cond: u32,
        elem_va: u32,
        count: usize,
        ranges: Option<(Bounds, &[u64])>,
    ) -> Vec<u32> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        // a word not kept is read at title address 0, the arena's start, aligned for every size:
        // never at an address the title did not give in range, or under a lane that is off
        let nowhere = self.b.const_u64(0);
        if let Some((bounds, ends)) = ranges
            && ends.len() > 1
        {
            let kept = self.guards(cond, bounds, ends);
            let whole = kept[count - 1];
            // The ends increase by four, so a word that fits implies all earlier words fit.
            let bytes = self.b.const_u64(4 * count as u64);
            let (_, size) = self.b.arena_and_size();
            let last = self.b.emit_res(OP_I_SUB, u64_ty, &[size, bytes]);
            let crosses = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[elem_va, last]);
            let redirect = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[whole, crosses]);
            let elem_va = self.b.select(u64_ty, redirect, nowhere, elem_va);
            return (0..count)
                .map(|k| {
                    let at = if k == 0 {
                        elem_va
                    } else {
                        let off = self.b.const_u64(4 * k as u64);
                        self.b.emit_res(OP_I_ADD, u64_ty, &[elem_va, off])
                    };
                    let at = self.b.select(u64_ty, kept[k], at, nowhere);
                    let word = self.phys_load_u32(at);
                    self.b.select(u32_ty, kept[k], word, zero)
                })
                .collect();
        }
        let first = self.guard(cond, ranges, 0);
        let elem_va = self.b.select(u64_ty, first, elem_va, nowhere);
        let words = if name.contains("_ubyte") {
            let b0 = self.phys_load_u8(elem_va);
            vec![self.b.emit_res(OP_U_CONVERT, u32_ty, &[b0])]
        } else if name.contains("_sbyte") {
            let b0 = self.phys_load_u8(elem_va);
            vec![self.b.emit_res(OP_S_CONVERT, u32_ty, &[b0])]
        } else if name.contains("_ushort") || name.contains("_short_d16") {
            let h0 = self.phys_load_u16(elem_va);
            vec![self.b.emit_res(OP_U_CONVERT, u32_ty, &[h0])]
        } else if name.contains("_sshort") {
            let h0 = self.phys_load_u16(elem_va);
            vec![self.b.emit_res(OP_S_CONVERT, u32_ty, &[h0])]
        } else {
            self.load_words(elem_va, count, false)
        };
        words.into_iter().map(|word| self.b.select(u32_ty, first, word, zero)).collect()
    }

    fn lower_phys_store_guarded(
        &mut self,
        name: &str,
        cond: u32,
        elem_va: u32,
        src_reg: u8,
        dwords: u8,
        ranges: Option<(Bounds, &[u64])>,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let u8_ty = self.b.ty_u8();
        let u16_ty = self.b.ty_u16();

        let count = mem_dword_count(name, dwords) as usize;
        let mut vals = Vec::with_capacity(count);
        for k in 0..count {
            vals.push(self.read_vgpr(src_reg.saturating_add(k as u8)));
        }

        let merge_lbl = self.b.alloc_id();
        if ranges.is_some_and(|(_, ends)| ends.len() > 1) {
            let whole = self.guard(cond, ranges, count - 1);
            let wide_lbl = self.b.alloc_id();
            let parts_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(whole, wide_lbl, parts_lbl);
            self.b.label(wide_lbl);
            self.invalidate_cache();
            self.store_words(elem_va, &vals);
            self.b.branch(merge_lbl);
            self.b.label(parts_lbl);
            self.invalidate_cache();
            let first = self.guard(cond, ranges, 0);
            let in_lbl = self.b.alloc_id();
            let parts_done = self.b.alloc_id();
            self.b.selection_merge(parts_done);
            self.b.branch_cond(first, in_lbl, parts_done);
            self.b.label(in_lbl);
            self.invalidate_cache();
            for (k, &v) in vals.iter().enumerate() {
                let off = self.b.const_u64(k as u64 * 4);
                let va = self.b.emit_res(OP_I_ADD, u64_ty, &[elem_va, off]);
                if k == 0 {
                    self.phys_store_u32(va, v);
                    continue;
                }
                let fits = self.guard(cond, ranges, k);
                let then_lbl = self.b.alloc_id();
                let next_lbl = self.b.alloc_id();
                self.b.selection_merge(next_lbl);
                self.b.branch_cond(fits, then_lbl, next_lbl);
                self.b.label(then_lbl);
                self.phys_store_u32(va, v);
                self.b.branch(next_lbl);
                self.b.label(next_lbl);
            }
            self.b.branch(parts_done);
            self.b.label(parts_done);
            self.b.branch(merge_lbl);
        } else {
            let first = self.guard(cond, ranges, 0);
            let then_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(first, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            self.invalidate_cache();
            if name.contains("_byte_d16_hi") {
                let c16 = self.b.const_u32(16);
                let sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[vals[0], c16]);
                let b0 = self.b.emit_res(OP_U_CONVERT, u8_ty, &[sh]);
                self.phys_store_u8(elem_va, b0);
            } else if name.contains("_byte") {
                let b0 = self.b.emit_res(OP_U_CONVERT, u8_ty, &[vals[0]]);
                self.phys_store_u8(elem_va, b0);
            } else if name.contains("_short_d16_hi") {
                let c16 = self.b.const_u32(16);
                let sh = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[vals[0], c16]);
                let h0 = self.b.emit_res(OP_U_CONVERT, u16_ty, &[sh]);
                self.phys_store_u16(elem_va, h0);
            } else if name.contains("_short") {
                let h0 = self.b.emit_res(OP_U_CONVERT, u16_ty, &[vals[0]]);
                self.phys_store_u16(elem_va, h0);
            } else {
                self.store_words(elem_va, &vals);
            }
            self.b.branch(merge_lbl);
        }
        self.b.label(merge_lbl);
        self.invalidate_cache();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_phys_atomic(
        &mut self,
        name: &str,
        cond: u32,
        elem_va: u32,
        data_reg: u8,
        dwords: u8,
        _is_buffer: bool,
        glc: bool,
    ) -> Result<(), SpirvError> {
        let dst_opt = glc.then_some(data_reg);
        self.lower_flat_atomic(name, cond, elem_va, data_reg, dst_opt, dwords)
    }

    fn lower_flat_atomic(
        &mut self,
        name: &str,
        cond: u32,
        elem_va: u32,
        data_reg: u8,
        dst_reg: Option<u8>,
        _dwords: u8,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let zero32 = self.b.const_u32(0);
        let zero64 = self.b.const_u64(0);
        let is_64 = name.ends_with("_x2");
        let is_cmpswap = name.contains("cmpswap");
        let is_f32 = name.contains("_f32") || name.contains("fmin") || name.contains("fmax") || name.contains("fadd");

        let scope = self.b.const_u32(SCOPE_DEVICE);
        let sem = self.b.const_u32(MEM_SEM_NONE);

        if is_64 {
            self.b.add_capability(CAP_INT64_ATOMICS);
            let val0 = {
                let lo = self.read_vgpr(data_reg);
                let hi = self.read_vgpr(data_reg.saturating_add(1));
                self.pack_u64(lo, hi)
            };
            let cmp0 = if is_cmpswap {
                let lo = self.read_vgpr(data_reg.saturating_add(2));
                let hi = self.read_vgpr(data_reg.saturating_add(3));
                self.pack_u64(lo, hi)
            } else {
                zero64
            };
            let res_var = self.b.temp_var(u64_ty, zero64);

            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(cond, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            self.invalidate_cache();

            let ptr = self.phys_ptr(elem_va, u64_ty, 8);
            let old = if is_cmpswap {
                self.b.emit_res(
                    OP_ATOMIC_COMPARE_EXCHANGE,
                    u64_ty,
                    &[ptr, scope, sem, sem, val0, cmp0],
                )
            } else {
                let op = atomic_op_from_name(name);
                self.b.emit_res(op, u64_ty, &[ptr, scope, sem, val0])
            };
            self.b.store(res_var, old);

            self.b.branch(merge_lbl);
            self.b.label(merge_lbl);
            self.invalidate_cache();

            if let Some(dreg) = dst_reg {
                let res = self.b.load(u64_ty, res_var);
                let (lo, hi) = self.unpack_u64(res);
                self.write_vgpr(dreg, lo);
                self.write_vgpr(dreg.saturating_add(1), hi);
            }
        } else {
            let val0 = self.read_vgpr(data_reg);
            let cmp0 = if is_cmpswap {
                self.read_vgpr(data_reg.saturating_add(1))
            } else {
                zero32
            };
            let before_lbl = self.b.current_label();
            let then_lbl = self.b.alloc_id();
            let merge_lbl = self.b.alloc_id();
            self.b.selection_merge(merge_lbl);
            self.b.branch_cond(cond, then_lbl, merge_lbl);
            self.b.label(then_lbl);
            self.invalidate_cache();

            let ptr = self.phys_ptr(elem_va, u32_ty, 4);
            let old = if is_cmpswap {
                self.b.emit_res(
                    OP_ATOMIC_COMPARE_EXCHANGE,
                    u32_ty,
                    &[ptr, scope, sem, sem, val0, cmp0],
                )
            } else if is_f32 {
                self.emit_cas_float_atomic(ptr, scope, sem, name, val0)
            } else if name.contains("_inc") || name.contains("_dec") {
                self.emit_cas_inc_dec_atomic(ptr, scope, sem, name.contains("_inc"), val0)
            } else {
                let op = atomic_op_from_name(name);
                self.b.emit_res(op, u32_ty, &[ptr, scope, sem, val0])
            };
            let then_end = self.b.current_label();
            self.b.branch(merge_lbl);
            self.b.label(merge_lbl);
            self.invalidate_cache();

            if let Some(dreg) = dst_reg {
                let res = self.b.phi(u32_ty, &[(old, then_end), (zero32, before_lbl)]);
                self.write_vgpr(dreg, res);
            }
        }
        Ok(())
    }

    fn emit_cas_float_atomic(
        &mut self,
        ptr: u32,
        scope: u32,
        sem: u32,
        name: &str,
        arg_u32: u32,
    ) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let arg_f = self.b.bitcast(f32_ty, arg_u32);
        let init = self.b.load_aligned(u32_ty, ptr, 4);
        let cur_var = self.b.local_var(u32_ty);
        self.b.store(cur_var, init);

        let hdr = self.b.alloc_id();
        let body = self.b.alloc_id();
        let cont = self.b.alloc_id();
        let merge = self.b.alloc_id();

        self.b.branch(hdr);
        self.b.label(hdr);
        self.b.loop_merge(merge, cont);
        self.b.branch(body);

        self.b.label(body);
        let expected = self.b.load(u32_ty, cur_var);
        let exp_f = self.b.bitcast(f32_ty, expected);
        let next_f = if name.contains("min") {
            self.b.glsl(f32_ty, GLSL_N_MIN, &[exp_f, arg_f])
        } else if name.contains("max") {
            self.b.glsl(f32_ty, GLSL_N_MAX, &[exp_f, arg_f])
        } else {
            self.b.emit_res(OP_F_ADD, f32_ty, &[exp_f, arg_f])
        };
        let next_u = self.b.bitcast(u32_ty, next_f);
        let actual = self.b.emit_res(
            OP_ATOMIC_COMPARE_EXCHANGE,
            u32_ty,
            &[ptr, scope, sem, sem, next_u, expected],
        );
        self.b.store(cur_var, actual);
        let ok = self.b.emit_res(OP_I_EQUAL, bool_ty, &[actual, expected]);
        self.b.branch_cond(ok, merge, cont);

        self.b.label(cont);
        self.b.branch(hdr);

        self.b.label(merge);
        self.invalidate_cache();
        self.b.load(u32_ty, cur_var)
    }

    fn emit_cas_inc_dec_atomic(
        &mut self,
        ptr: u32,
        scope: u32,
        sem: u32,
        is_inc: bool,
        bound: u32,
    ) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let init = self.b.load_aligned(u32_ty, ptr, 4);
        let cur_var = self.b.local_var(u32_ty);
        self.b.store(cur_var, init);

        let hdr = self.b.alloc_id();
        let body = self.b.alloc_id();
        let cont = self.b.alloc_id();
        let merge = self.b.alloc_id();

        self.b.branch(hdr);
        self.b.label(hdr);
        self.b.loop_merge(merge, cont);
        self.b.branch(body);

        self.b.label(body);
        let expected = self.b.load(u32_ty, cur_var);
        let next = if is_inc {
            let wrap = self
                .b
                .emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[expected, bound]);
            let plus1 = self.b.emit_res(OP_I_ADD, u32_ty, &[expected, one]);
            self.b.select(u32_ty, wrap, zero, plus1)
        } else {
            let eq0 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[expected, zero]);
            let gt = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[expected, bound]);
            let wrap = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[eq0, gt]);
            let minus1 = self.b.emit_res(OP_I_SUB, u32_ty, &[expected, one]);
            self.b.select(u32_ty, wrap, bound, minus1)
        };
        let actual = self.b.emit_res(
            OP_ATOMIC_COMPARE_EXCHANGE,
            u32_ty,
            &[ptr, scope, sem, sem, next, expected],
        );
        self.b.store(cur_var, actual);
        let ok = self.b.emit_res(OP_I_EQUAL, bool_ty, &[actual, expected]);
        self.b.branch_cond(ok, merge, cont);

        self.b.label(cont);
        self.b.branch(hdr);

        self.b.label(merge);
        self.invalidate_cache();
        self.b.load(u32_ty, cur_var)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_ds(
        &mut self,
        inst: &Instruction,
        name: &str,
        dst: Option<Operand>,
        addr: Option<Operand>,
        data: &[Operand],
        offset0: u8,
        offset1: u8,
        gds: bool,
    ) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);

        if gds || name.starts_with("ds_gws") || name == "ds_ordered_count" {
            return Err(SpirvError::UnsupportedOpcode {
                offset: inst.offset,
                opcode: format!("{name} on GDS"),
            });
        }

        match name {
            "ds_nop" => return Ok(()),
            "ds_swizzle_b32" => {
                let bool_ty = self.b.ty_bool();
                let val = addr.map_or(zero, |o| self.read_op_u32(&o));
                let pattern = u16::from(offset0) | (u16::from(offset1) << 8);
                let lane = self.hw_subgroup_local_id();
                let target_lane = if pattern & 0x8000 != 0 {
                    let c3 = self.b.const_u32(3);
                    let c1 = self.b.const_u32(1);
                    let q_mask = self.b.const_u32(0xFFFF_FFFC);
                    let q_base = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, q_mask]);
                    let q_lane = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c3]);
                    let sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[q_lane, c1]);
                    let pat_c = self.b.const_u32(u32::from(pattern & 0xFF));
                    let sel = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[pat_c, sh]);
                    let nib = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sel, c3]);
                    self.b.emit_res(OP_BITWISE_OR, u32_ty, &[q_base, nib])
                } else {
                    let and_m = self.b.const_u32(u32::from(pattern & 0x1F) | 0x20);
                    let or_m = self.b.const_u32(u32::from((pattern >> 5) & 0x1F));
                    let xor_m = self.b.const_u32(u32::from((pattern >> 10) & 0x1F));
                    let t1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, and_m]);
                    let t2 = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[t1, or_m]);
                    self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[t2, xor_m])
                };
                let (res, hw_on) = self.safe_subgroup_shuffle_status(val, target_lane, true);
                let on = match (hw_on, self.exec_bit_of_hw_lane(target_lane)) {
                    (Some(a), Some(b)) => Some(self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[a, b])),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                };
                let res = match on {
                    Some(on) => self.b.select(u32_ty, on, res, zero),
                    None => res,
                };
                if let Some(Operand::Vector { reg, .. }) = dst {
                    self.write_vgpr(reg, res);
                }
                return Ok(());
            }
            "ds_bpermute_b32" | "ds_permute_b32" => {
                // On GFX10.3 Wave64 both instructions operate independently within each 32-lane
                // half (`other = (lane & !31) | (((addr + off16) >> 2) & 31)`), so under
                // `Wave64::Paired` each half is already one hardware 32-lane subgroup.
                let bool_ty = self.b.ty_bool();
                let addr_v = addr.map_or(zero, |o| self.read_op_u32(&o));
                let val = data.first().map_or(zero, |o| self.read_op_u32(o));
                let c2 = self.b.const_u32(2);
                let mask = self.b.const_u32(31);
                let addr_v = if offset0 != 0 || offset1 != 0 {
                    let off = self.b.const_u32(u32::from(offset0) | u32::from(offset1) << 8);
                    self.b.emit_res(OP_I_ADD, u32_ty, &[addr_v, off])
                } else {
                    addr_v
                };
                let lane_raw = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[addr_v, c2]);
                let target_lane = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane_raw, mask]);
                let hw_wave64 = self.wave64 && !self.w64.active();
                if name == "ds_permute_b32" {
                    self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                    self.b.add_capability(CAP_GROUP_NON_UNIFORM_SHUFFLE);
                    let hw_lane = self.hw_subgroup_local_id();
                    let own = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[hw_lane, mask]);
                    let target = if self.cfg.modifies_exec && !self.exec_all {
                        let on = self.exec_active();
                        let nowhere = self.b.const_u32(32);
                        self.b.select(u32_ty, on, target_lane, nowhere)
                    } else {
                        target_lane
                    };
                    let half = hw_wave64.then(|| {
                        let c32 = self.b.const_u32(32);
                        self.b.emit_res(OP_BITWISE_AND, u32_ty, &[hw_lane, c32])
                    });
                    let scope = self.b.const_u32(SCOPE_SUBGROUP);
                    let guard_mask = if self.opts.target.guarded_lane_shuffle
                        || !super::every_lane_on_host(self.opts)
                    {
                        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
                        let uvec4_ty = self.b.ty_uvec4();
                        let yes = self.b.const_bool(true);
                        let ballot = self.b.emit_res(
                            OP_GROUP_NON_UNIFORM_BALLOT,
                            uvec4_ty,
                            &[scope, yes],
                        );
                        let lo = self.b.composite_extract(u32_ty, ballot, 0);
                        if let Some(half) = half {
                            let hi = self.b.composite_extract(u32_ty, ballot, 1);
                            let is_hi = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[half, zero]);
                            Some(self.b.select(u32_ty, is_hi, hi, lo))
                        } else {
                            Some(lo)
                        }
                    } else {
                        None
                    };
                    let mut res = zero;
                    for source in 0..32u32 {
                        let source_c = self.b.const_u32(source);
                        let source_hw = match half {
                            Some(half) => self.b.emit_res(OP_BITWISE_OR, u32_ty, &[half, source_c]),
                            None => source_c,
                        };
                        let (src_lane, src_live) = match guard_mask {
                            Some(word) => {
                                let bit = self.b.const_u32(1u32 << source);
                                let masked = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[word, bit]);
                                let live = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[masked, zero]);
                                let safe = self.b.select(u32_ty, live, source_hw, hw_lane);
                                (safe, Some(live))
                            }
                            None => (source_hw, None),
                        };
                        let to = self.b.emit_res(
                            OP_GROUP_NON_UNIFORM_SHUFFLE,
                            u32_ty,
                            &[scope, target, src_lane],
                        );
                        let sent = self.b.emit_res(
                            OP_GROUP_NON_UNIFORM_SHUFFLE,
                            u32_ty,
                            &[scope, val, src_lane],
                        );
                        let eq = self.b.emit_res(OP_I_EQUAL, bool_ty, &[to, own]);
                        let hit = match src_live {
                            Some(live) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[live, eq]),
                            None => eq,
                        };
                        res = self.b.select(u32_ty, hit, sent, res);
                    }
                    if let Some(Operand::Vector { reg, .. }) = dst {
                        self.write_vgpr(reg, res);
                    }
                    return Ok(());
                }
                let target_lane = if hw_wave64 {
                    let lane = self.hw_subgroup_local_id();
                    let half = self.b.const_u32(32);
                    let half = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, half]);
                    self.b.emit_res(OP_BITWISE_OR, u32_ty, &[target_lane, half])
                } else {
                    target_lane
                };
                let (res, hw_on) = self.safe_subgroup_shuffle_status(val, target_lane, true);
                let on = match (hw_on, self.exec_bit_of_hw_lane(target_lane)) {
                    (Some(a), Some(b)) => Some(self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[a, b])),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                };
                let res = match on {
                    Some(on) => self.b.select(u32_ty, on, res, zero),
                    None => res,
                };
                if let Some(Operand::Vector { reg, .. }) = dst {
                    self.write_vgpr(reg, res);
                }
                return Ok(());
            }
            "ds_append" | "ds_consume" => {
                let lo = self.read_sgpr(126);
                let mut lanes = self.b.emit_res(OP_BIT_COUNT, u32_ty, &[lo]);
                if self.wave64 {
                    let hi = self.read_sgpr(127);
                    let n_hi = self.b.emit_res(OP_BIT_COUNT, u32_ty, &[hi]);
                    lanes = self.b.emit_res(OP_I_ADD, u32_ty, &[lanes, n_hi]);
                }
                let at = self
                    .b
                    .const_u32(u32::from(offset0) | (u32::from(offset1) << 8));
                let op = if name == "ds_append" {
                    OP_ATOMIC_I_ADD
                } else {
                    OP_ATOMIC_I_SUB
                };
                if self.w64.active() {
                    let v = self.w64_ds_append_consume(op, at, lanes);
                    if let Some(Operand::Vector { reg, .. }) = dst {
                        self.write_vgpr(reg, v);
                    }
                    return Ok(());
                }
                self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
                let bool_ty = self.b.ty_bool();
                let result = self.b.temp_var(u32_ty, zero);
                let scope = self.b.const_u32(SCOPE_SUBGROUP);
                let wg = self.b.const_u32(SCOPE_WORKGROUP);
                let sem = self.b.const_u32(MEM_SEM_NONE);
                self.emit_guarded(|ctx| {
                    let elected = ctx
                        .b
                        .emit_res(OP_GROUP_NON_UNIFORM_ELECT, bool_ty, &[scope]);
                    let then_lbl = ctx.b.alloc_id();
                    let merge_lbl = ctx.b.alloc_id();
                    ctx.b.selection_merge(merge_lbl);
                    ctx.b.branch_cond(elected, then_lbl, merge_lbl);
                    ctx.b.label(then_lbl);
                    let old = ctx.lds_access(at, |ctx, ptr| ctx.b.emit_res(op, u32_ty, &[ptr, wg, sem, lanes]));
                    ctx.b.store(result, old);
                    ctx.b.branch(merge_lbl);
                    ctx.b.label(merge_lbl);
                    let mine = ctx.b.load(u32_ty, result);
                    let first = ctx
                        .b
                        .emit_res(OP_GROUP_NON_UNIFORM_BROADCAST_FIRST, u32_ty, &[scope, mine]);
                    ctx.b.store(result, first);
                });
                self.invalidate_cache();
                if let Some(Operand::Vector { reg, .. }) = dst {
                    let v = self.b.load(u32_ty, result);
                    self.write_vgpr(reg, v);
                }
                return Ok(());
            }
            _ => {}
        }

        // Synchronize virtual Wave64 halves before LDS hazards, before any SSA value is computed, so cooperative yields never span live SSA operands.
        if self.w64.plan.needs_lds_sync {
            if name.starts_with("ds_read") {
                if self.w64_lds_written {
                    self.w64_lds_sync();
                }
                self.w64_lds_read = true;
            } else if name.starts_with("ds_write") {
                if self.w64_lds_read {
                    self.w64_lds_sync();
                }
                self.w64_lds_written = true;
            } else {
                if self.w64_lds_written || self.w64_lds_read {
                    self.w64_lds_sync();
                }
                self.w64_lds_written = true;
                self.w64_lds_read = true;
            }
        }
        let base_addr = addr.map_or(zero, |o| self.read_op_u32(&o));
        let off16 = u32::from(offset0) | (u32::from(offset1) << 8);
        let is_pair = name.contains("2_b") || name.contains("2st64_");

        if is_pair {
            let stride: u32 = if name.contains("2st64_") {
                if name.ends_with("_b64") { 512 } else { 256 }
            } else if name.ends_with("_b64") {
                8
            } else {
                4
            };
            let off_a = self.b.const_u32(u32::from(offset0) * stride);
            let off_b = self.b.const_u32(u32::from(offset1) * stride);
            let addr_a = self.b.emit_res(OP_I_ADD, u32_ty, &[base_addr, off_a]);
            let addr_b = self.b.emit_res(OP_I_ADD, u32_ty, &[base_addr, off_b]);
            let elem_dwords: u8 = if name.ends_with("_b64") { 2 } else { 1 };

            if name.starts_with("ds_read") {
                if let Some(Operand::Vector { reg, .. }) = dst {
                    for k in 0..elem_dwords {
                        let ko = self.b.const_u32(u32::from(k) * 4);
                        let aa = self.b.emit_res(OP_I_ADD, u32_ty, &[addr_a, ko]);
                        let va = self.lds_load(aa);
                        self.write_vgpr(reg.saturating_add(k), va);
                    }
                    for k in 0..elem_dwords {
                        let ko = self.b.const_u32(u32::from(k) * 4);
                        let ab = self.b.emit_res(OP_I_ADD, u32_ty, &[addr_b, ko]);
                        let vb = self.lds_load(ab);
                        self.write_vgpr(reg.saturating_add(elem_dwords + k), vb);
                    }
                }
            } else if name.starts_with("ds_write")
                && let (
                    Some(&Operand::Vector { reg: r0, .. }),
                    Some(&Operand::Vector { reg: r1, .. }),
                ) = (data.first(), data.get(1))
                {
                    let mut v0s = Vec::new();
                    let mut v1s = Vec::new();
                    for k in 0..elem_dwords {
                        v0s.push(self.read_vgpr(r0.saturating_add(k)));
                        v1s.push(self.read_vgpr(r1.saturating_add(k)));
                    }
                    self.emit_guarded(|ctx| {
                        for k in 0..elem_dwords {
                            let ko = ctx.b.const_u32(u32::from(k) * 4);
                            let aa = ctx.b.emit_res(OP_I_ADD, u32_ty, &[addr_a, ko]);
                            ctx.lds_access(aa, |ctx, pa| {
                                ctx.b.store(pa, v0s[k as usize]);
                                zero
                            });
                            let ab = ctx.b.emit_res(OP_I_ADD, u32_ty, &[addr_b, ko]);
                            ctx.lds_access(ab, |ctx, pb| {
                                ctx.b.store(pb, v1s[k as usize]);
                                zero
                            });
                        }
                    });
                }
            return Ok(());
        }

        let off_c = self.b.const_u32(off16);
        let eff_addr = self.b.emit_res(OP_I_ADD, u32_ty, &[base_addr, off_c]);

        if name.starts_with("ds_read") {
            let Some(Operand::Vector { reg, dwords }) = dst else {
                return Ok(());
            };
            if name.contains("_u8") || name.contains("_i8") {
                let word = self.lds_load(eff_addr);
                let c3 = self.b.const_u32(3);
                let c8 = self.b.const_u32(8);
                let lane_b = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[eff_addr, c3]);
                let sh = self.b.emit_res(OP_I_MUL, u32_ty, &[lane_b, c8]);
                let op = if name.contains("_i8") {
                    OP_BITFIELD_S_EXTRACT
                } else {
                    OP_BITFIELD_U_EXTRACT
                };
                let val = self.b.emit_res(op, u32_ty, &[word, sh, c8]);
                self.write_ds_narrow(name, reg, val);
            } else if name.contains("_u16") || name.contains("_i16") {
                let word = self.lds_load(eff_addr);
                let c2 = self.b.const_u32(2);
                let c8 = self.b.const_u32(8);
                let c16 = self.b.const_u32(16);
                let half_b = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[eff_addr, c2]);
                let sh = self.b.emit_res(OP_I_MUL, u32_ty, &[half_b, c8]);
                let op = if name.contains("_i16") {
                    OP_BITFIELD_S_EXTRACT
                } else {
                    OP_BITFIELD_U_EXTRACT
                };
                let val = self.b.emit_res(op, u32_ty, &[word, sh, c16]);
                self.write_ds_narrow(name, reg, val);
            } else {
                let count = mem_dword_count(name, dwords);
                for k in 0..count {
                    let ko = self.b.const_u32(u32::from(k) * 4);
                    let ak = self.b.emit_res(OP_I_ADD, u32_ty, &[eff_addr, ko]);
                    let val = self.lds_load(ak);
                    self.write_vgpr(reg.saturating_add(k), val);
                }
            }
        } else if name.starts_with("ds_write") {
            let Some(&Operand::Vector { reg, dwords }) = data.first() else {
                return Ok(());
            };
            let mut val = self.read_vgpr(reg);
            if name.ends_with("_d16_hi") {
                let c16 = self.b.const_u32(16);
                val = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[val, c16]);
            }
            if name.contains("_b8") {
                let c3 = self.b.const_u32(3);
                let c8 = self.b.const_u32(8);
                let lane_b = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[eff_addr, c3]);
                let sh = self.b.emit_res(OP_I_MUL, u32_ty, &[lane_b, c8]);
                let cff = self.b.const_u32(0xFF);
                let byte_val = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[val, cff]);
                let shifted_val = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[byte_val, sh]);
                let mask_hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[cff, sh]);
                let inv_mask = self.b.emit_res(OP_NOT, u32_ty, &[mask_hi]);
                let scope = self.b.const_u32(SCOPE_WORKGROUP);
                let sem = self.b.const_u32(MEM_SEM_NONE);
                self.emit_guarded(|ctx| {
                    ctx.lds_access(eff_addr, |ctx, ptr| {
                        let _ = ctx.b.emit_res(OP_ATOMIC_AND, u32_ty, &[ptr, scope, sem, inv_mask]);
                        ctx.b.emit_res(OP_ATOMIC_OR, u32_ty, &[ptr, scope, sem, shifted_val])
                    });
                });
            } else if name.contains("_b16") {
                let c2 = self.b.const_u32(2);
                let c8 = self.b.const_u32(8);
                let cffff = self.b.const_u32(0xFFFF);
                let half_b = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[eff_addr, c2]);
                let sh = self.b.emit_res(OP_I_MUL, u32_ty, &[half_b, c8]);
                let h_val = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[val, cffff]);
                let shifted_val = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[h_val, sh]);
                let mask_hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[cffff, sh]);
                let inv_mask = self.b.emit_res(OP_NOT, u32_ty, &[mask_hi]);
                let scope = self.b.const_u32(SCOPE_WORKGROUP);
                let sem = self.b.const_u32(MEM_SEM_NONE);
                self.emit_guarded(|ctx| {
                    ctx.lds_access(eff_addr, |ctx, ptr| {
                        let _ = ctx.b.emit_res(OP_ATOMIC_AND, u32_ty, &[ptr, scope, sem, inv_mask]);
                        ctx.b.emit_res(OP_ATOMIC_OR, u32_ty, &[ptr, scope, sem, shifted_val])
                    });
                });
            } else {
                let count = mem_dword_count(name, dwords);
                let mut vals = Vec::new();
                for k in 0..count {
                    vals.push(self.read_vgpr(reg.saturating_add(k)));
                }
                self.emit_guarded(|ctx| {
                    for k in 0..count {
                        let ko = ctx.b.const_u32(u32::from(k) * 4);
                        let ak = ctx.b.emit_res(OP_I_ADD, u32_ty, &[eff_addr, ko]);
                        ctx.lds_access(ak, |ctx, ptr| {
                            ctx.b.store(ptr, vals[k as usize]);
                            zero
                        });
                    }
                });
            }
        } else {
            let val0 = data.first().map_or(zero, |o| self.read_op_u32(o));
            let val1 = data.get(1).map_or(zero, |o| self.read_op_u32(o));
            let res_var = self.b.temp_var(u32_ty, zero);
            let scope = self.b.const_u32(SCOPE_WORKGROUP);
            let sem = self.b.const_u32(MEM_SEM_NONE);
            let is_cmpst = name.contains("cmpst");
            let is_wrxchg = name.contains("wrxchg");
            let is_f32 = name.ends_with("_f32");
            let compares = is_f32 && (name.contains("min") || name.contains("max"));
            let val0 = if compares { self.flush_f32_input(val0) } else { val0 };

            self.emit_guarded(|ctx| {
                let old = ctx.lds_access(eff_addr, |ctx, ptr| if is_cmpst {
                    ctx.b.emit_res(
                        OP_ATOMIC_COMPARE_EXCHANGE,
                        u32_ty,
                        &[ptr, scope, sem, sem, val1, val0],
                    )
                } else if is_wrxchg {
                    ctx.b.emit_res(OP_ATOMIC_EXCHANGE, u32_ty, &[ptr, scope, sem, val0])
                } else if is_f32 {
                    let f32_ty = ctx.b.ty_f32();
                    let bool_ty = ctx.b.ty_bool();
                    let arg_f = ctx.b.bitcast(f32_ty, val0);
                    let init = ctx.b.load(u32_ty, ptr);
                    let cur_v = ctx.b.local_var(u32_ty);
                    ctx.b.store(cur_v, init);
                    let hdr = ctx.b.alloc_id();
                    let body = ctx.b.alloc_id();
                    let cont = ctx.b.alloc_id();
                    let merge = ctx.b.alloc_id();
                    ctx.b.branch(hdr);
                    ctx.b.label(hdr);
                    ctx.b.loop_merge(merge, cont);
                    ctx.b.branch(body);
                    ctx.b.label(body);
                    let exp = ctx.b.load(u32_ty, cur_v);
                    let seen = if compares { ctx.flush_f32_input(exp) } else { exp };
                    let exp_f = ctx.b.bitcast(f32_ty, seen);
                    let nxt_f = if name.contains("min") {
                        ctx.b.glsl(f32_ty, GLSL_N_MIN, &[exp_f, arg_f])
                    } else if name.contains("max") {
                        ctx.b.glsl(f32_ty, GLSL_N_MAX, &[exp_f, arg_f])
                    } else {
                        ctx.b.emit_res(OP_F_ADD, f32_ty, &[exp_f, arg_f])
                    };
                    let nxt_u = ctx.b.bitcast(u32_ty, nxt_f);
                    let act = ctx.b.emit_res(
                        OP_ATOMIC_COMPARE_EXCHANGE,
                        u32_ty,
                        &[ptr, scope, sem, sem, nxt_u, exp],
                    );
                    ctx.b.store(cur_v, act);
                    let ok = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[act, exp]);
                    ctx.b.branch_cond(ok, merge, cont);
                    ctx.b.label(cont);
                    ctx.b.branch(hdr);
                    ctx.b.label(merge);
                    ctx.b.load(u32_ty, cur_v)
                } else {
                    let op = if name.contains("_min_i") || name.contains("_min_rtn_i") {
                        OP_ATOMIC_S_MIN
                    } else if name.contains("_min_u") || name.contains("_min_rtn_u") {
                        OP_ATOMIC_U_MIN
                    } else if name.contains("_max_i") || name.contains("_max_rtn_i") {
                        OP_ATOMIC_S_MAX
                    } else if name.contains("_max_u") || name.contains("_max_rtn_u") {
                        OP_ATOMIC_U_MAX
                    } else {
                        atomic_op_from_name(name)
                    };
                    ctx.b.emit_res(op, u32_ty, &[ptr, scope, sem, val0])
                });
                ctx.b.store(res_var, old);
            });

            if let Some(Operand::Vector { reg, .. }) = dst {
                let res = self.b.load(u32_ty, res_var);
                self.write_vgpr(reg, res);
            }
        }
        Ok(())
    }
}

impl LoweringCtx<'_> {
    fn write_ds_narrow(&mut self, name: &str, reg: u8, val: u32) {
        if !name.contains("_d16") {
            self.write_vgpr(reg, val);
            return;
        }
        let u32_ty = self.b.ty_u32();
        let old = self.read_vgpr(reg);
        let at = self.b.const_u32(if name.ends_with("_hi") { 16 } else { 0 });
        let c16 = self.b.const_u32(16);
        let merged = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[old, val, at, c16]);
        self.write_vgpr(reg, merged);
    }
}

fn buffer_atomic_op_kind(name: &str) -> Option<u32> {
    Some(match name.strip_prefix("buffer_atomic_")? {
        "swap" => RAW_DESC_ATOMIC_SWAP,
        "cmpswap" => RAW_DESC_ATOMIC_CMPSWAP,
        "add" => RAW_DESC_ATOMIC_ADD,
        "sub" => RAW_DESC_ATOMIC_SUB,
        "smin" => RAW_DESC_ATOMIC_SMIN,
        "umin" => RAW_DESC_ATOMIC_UMIN,
        "smax" => RAW_DESC_ATOMIC_SMAX,
        "umax" => RAW_DESC_ATOMIC_UMAX,
        "and" => RAW_DESC_ATOMIC_AND,
        "or" => RAW_DESC_ATOMIC_OR,
        "xor" => RAW_DESC_ATOMIC_XOR,
        _ => return None,
    })
}

fn format_comp_count(name: &str) -> usize {
    if name.ends_with("_xyzw") {
        4
    } else if name.ends_with("_xyz") {
        3
    } else if name.ends_with("_xy") {
        2
    } else {
        1
    }
}

fn mem_dword_count(name: &str, decoded_dwords: u8) -> u8 {
    if name.contains("x4") || name.contains("_b128") {
        4
    } else if name.contains("x3") || name.contains("_b96") {
        3
    } else if name.contains("x2") || name.contains("_b64") {
        2
    } else if name.contains("dword") || name.contains("_b32") {
        1
    } else {
        decoded_dwords.max(1)
    }
}

/// The GFX11/GFX12 number of GFX10 buffer format `fmt`. 0 where the host has none: the 10_11_11 and
/// 11_11_10 formats that are not FLOAT, and 10_10_10_2 USCALED and SSCALED.
pub fn gfx11_buffer_format(fmt: u32) -> u32 {
    match fmt {
        1..=29 => fmt,
        36 => 30,
        43 => 31,
        44 | 45 => fmt - 12,
        48..=77 => fmt - 14,
        _ => 0,
    }
}

pub const CARD_CHECK_HEAD: u64 = 16;
pub const CARD_CHECK_RECORD: u64 = 48;
pub const CARD_CHECK_KEPT: u64 = 4096;
pub const CARD_CHECK_KINDS: [&str; 8] =
    ["typed load by index", "load", "typed load", "d16 typed load", "store", "typed store", "d16 typed store", "scalar load"];
pub(crate) const CARD_CHECK_SCALAR_LOAD: u32 = 7;

pub const CARD_FORMATS_GFX12: [u128; 2] = [0x3fff_ffff_3810_3fff_fffe; 2];

pub fn card_format_candidates() -> u128 {
    (1..=77).filter(|&f| gfx11_buffer_format(f) != 0).fold(0, |set, f| set | 1 << f)
}

/// GFX10 buffer format `fmt` (1-77) as a table entry: channel widths from X in bits 0-5, 6-11, 12-17, 18-23; number format in 24-26 (0 UNORM, 1 SNORM, 2 USCALED, 3 SSCALED, 4 UINT, 5 SINT, 6 FLOAT);
/// channel count in 28-30. 0 for an invalid format.
pub(crate) fn gfx10_format_entry(fmt: u32) -> u32 {
    const N6: [u32; 6] = [0, 1, 2, 3, 4, 5];
    const N7: [u32; 7] = [0, 1, 2, 3, 4, 5, 6];
    let (widths, nfmt): ([u32; 4], u32) = match fmt {
        1..=6 => ([8, 0, 0, 0], N6[(fmt - 1) as usize]),
        7..=13 => ([16, 0, 0, 0], N7[(fmt - 7) as usize]),
        14..=19 => ([8, 8, 0, 0], N6[(fmt - 14) as usize]),
        20..=22 => ([32, 0, 0, 0], [4, 5, 6][(fmt - 20) as usize]),
        23..=29 => ([16, 16, 0, 0], N7[(fmt - 23) as usize]),
        30..=36 => ([11, 11, 10, 0], N7[(fmt - 30) as usize]),
        37..=43 => ([10, 11, 11, 0], N7[(fmt - 37) as usize]),
        44..=49 => ([2, 10, 10, 10], N6[(fmt - 44) as usize]),
        50..=55 => ([10, 10, 10, 2], N6[(fmt - 50) as usize]),
        56..=61 => ([8, 8, 8, 8], N6[(fmt - 56) as usize]),
        62..=64 => ([32, 32, 0, 0], [4, 5, 6][(fmt - 62) as usize]),
        65..=71 => ([16, 16, 16, 16], N7[(fmt - 65) as usize]),
        72..=74 => ([32, 32, 32, 0], [4, 5, 6][(fmt - 72) as usize]),
        75..=77 => ([32, 32, 32, 32], [4, 5, 6][(fmt - 75) as usize]),
        _ => return 0,
    };
    let count = widths.iter().filter(|&&w| w != 0).count() as u32;
    widths[0] | widths[1] << 6 | widths[2] << 12 | widths[3] << 18 | nfmt << 24 | count << 28
}

