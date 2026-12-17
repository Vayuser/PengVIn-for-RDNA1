use crate::gfx10::exec::Program;
use crate::gfx10::{Fields, Instruction, Operand};
use crate::harness::{IMAGE_SEED, INTERP_SEED, Layout, PUSH_BUDGET, PUSH_COUNT, PUSH_FROM, PUSH_HIGH, PUSH_IN, PUSH_LOW, PUSH_OUT, PUSH_TRACE, PUSH_TRASH, PUSH_ZERO};

use super::SpirvError;
use super::cfg::BasicBlock;
use super::execflow::const_lane;
use super::lower::LoweringCtx;
use super::ops::*;

pub(crate) struct State {
    pub layout: Layout,
    pub trace: bool,
    pub block: Option<u32>,
    lane: u32,
    input: u32,
    out: u32,
    track: u32,
    from: u32,
    count: u32,
    budget: u32,
    side: u32,
    loads: Option<u64>,
    loaded: u32,
    visits: u32,
    low: u32,
    high: u32,
    trash: u32,
    strayed: u32,
    slots: Vec<(u8, u8)>,
    pub points: Vec<(u32, u32)>,
}

impl State {
    pub fn new(code: &[u8], wave64: bool, vgprs: u16, mode: crate::harness::Mode) -> Result<Self, SpirvError> {
        let program = Program::new(code, wave64)?.with_vgprs(vgprs);
        Ok(Self {
            layout: Layout::of(&program),
            trace: mode.trace,
            block: mode.block,
            lane: 0,
            input: 0,
            out: 0,
            track: 0,
            from: 0,
            count: 0,
            budget: 0,
            side: 0,
            loads: mode.loads,
            loaded: 0,
            visits: 0,
            low: 0,
            high: 0,
            trash: 0,
            strayed: 0,
            slots: Vec::new(),
            points: Vec::new(),
        })
    }
}

fn fold_const(h: u32, w: u32) -> u32 {
    crate::gfx10::exec::num::fold(h, w)
}

impl LoweringCtx<'_> {
    fn hx(&self) -> &State {
        self.harness.as_ref().expect("harness mode")
    }

    fn hx_push(&mut self, dword: u32) -> u32 {
        let var = self.b.push_constants_var();
        self.b.add_interface_var(var);
        let u32_ty = self.b.ty_u32();
        let ptr_ty = self.b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let c0 = self.b.const_u32(0);
        let at = self.b.const_u32(dword);
        let ptr = self.b.access_chain(ptr_ty, var, &[c0, at]);
        self.b.load(u32_ty, ptr)
    }

    fn hx_push64(&mut self, dword: u32) -> u32 {
        let lo = self.hx_push(dword);
        let hi = self.hx_push(dword + 1);
        self.pack_u64(lo, hi)
    }

    fn hx_at(&mut self, base: u32, dwords: u32) -> u32 {
        let u64_ty = self.b.ty_u64();
        let off = self.b.const_u64(4 * u64::from(dwords));
        self.b.emit_res(OP_I_ADD, u64_ty, &[base, off])
    }

    fn hx_at_dyn(&mut self, base: u32, dwords: u32) -> u32 {
        let u64_ty = self.b.ty_u64();
        let u32_ty = self.b.ty_u32();
        let two = self.b.const_u32(2);
        let bytes = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[dwords, two]);
        let wide = self.b.emit_res(OP_U_CONVERT, u64_ty, &[bytes]);
        self.b.emit_res(OP_I_ADD, u64_ty, &[base, wide])
    }

    fn hx_load(&mut self, addr: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let blk = self.b.ty_phys_buf_block(u32_ty, 4);
        let blk_ptr = self.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, blk);
        let p = self.b.emit_res(OP_CONVERT_U_TO_PTR, blk_ptr, &[addr]);
        let elem = self.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let zero = self.b.const_u32(0);
        let ptr = self.b.access_chain(elem, p, &[zero]);
        self.b.load_aligned(u32_ty, ptr, 4)
    }

    fn hx_store(&mut self, addr: u32, value: u32) {
        let u32_ty = self.b.ty_u32();
        let blk = self.b.ty_phys_buf_block(u32_ty, 4);
        let blk_ptr = self.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, blk);
        let p = self.b.emit_res(OP_CONVERT_U_TO_PTR, blk_ptr, &[addr]);
        let elem = self.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let zero = self.b.const_u32(0);
        let ptr = self.b.access_chain(elem, p, &[zero]);
        self.b.store_aligned(ptr, value, 4);
    }

    fn hx_fold(&mut self, h: u32, w: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[h, w]);
        let k = self.b.const_u32(0x9E37_79B1);
        let m = self.b.emit_res(OP_I_MUL, u32_ty, &[x, k]);
        let c15 = self.b.const_u32(15);
        let s = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[m, c15]);
        self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[m, s])
    }

    fn hx_mix(&mut self, x: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let step = |ctx: &mut Self, x: u32, shift: u32, mul: Option<u32>| {
            let c = ctx.b.const_u32(shift);
            let s = ctx.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[x, c]);
            let x = ctx.b.emit_res(OP_BITWISE_XOR, u32_ty, &[x, s]);
            match mul {
                Some(m) => {
                    let m = ctx.b.const_u32(m);
                    ctx.b.emit_res(OP_I_MUL, u32_ty, &[x, m])
                }
                None => x,
            }
        };
        let x = step(self, x, 16, Some(0x85EB_CA6B));
        let x = step(self, x, 13, Some(0xC2B2_AE35));
        step(self, x, 16, None)
    }

    fn hx_unit(&mut self, h: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let m = self.hx_mix(h);
        let c8 = self.b.const_u32(8);
        let top = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[m, c8]);
        let f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[top]);
        let scale = self.b.const_f32(1.0 / 16_777_216.0);
        let r = self.b.emit_res(OP_F_MUL, f32_ty, &[f, scale]);
        self.b.bitcast(u32_ty, r)
    }

    pub(crate) fn harness_init(&mut self) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let layout = self.hx().layout.clone();
        let trace = self.hx().trace;
        let lane = self.subgroup_local_id();
        let group = self.harness_group();
        let wave = self.b.composite_extract(u32_ty, group, 0);
        let wave64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[wave]);
        let lane64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[lane]);
        let c64 = self.b.const_u64(64);
        let row = self.b.emit_res(OP_I_MUL, u64_ty, &[wave64, c64]);
        let slot = self.b.emit_res(OP_I_ADD, u64_ty, &[row, lane64]);

        let in_base = self.hx_push64(PUSH_IN);
        let in_bytes = self.b.const_u64(4 * layout.in_dwords() as u64);
        let in_off = self.b.emit_res(OP_I_MUL, u64_ty, &[wave64, in_bytes]);
        let input = self.b.emit_res(OP_I_ADD, u64_ty, &[in_base, in_off]);

        let out_base = self.hx_push64(PUSH_OUT);
        let lane_bytes = self.b.const_u64(4 * layout.lane_dwords() as u64);
        let out_off = self.b.emit_res(OP_I_MUL, u64_ty, &[slot, lane_bytes]);
        let out = self.b.emit_res(OP_I_ADD, u64_ty, &[out_base, out_off]);

        let zero = self.b.const_u32(0);
        let budget = self.b.local_var_init(u32_ty, zero);
        let start = self.hx_push(PUSH_BUDGET);
        self.b.store(budget, start);
        let side = self.b.local_var_init(u32_ty, zero);
        let loaded = self.b.local_var_init(u32_ty, zero);
        let visits = self.b.local_var_init(u32_ty, zero);
        let strayed = self.b.local_var_init(u32_ty, zero);
        let low = self.hx_push64(PUSH_LOW);
        let high = self.hx_push64(PUSH_HIGH);
        let trash = self.hx_push64(PUSH_TRASH);
        let (mut track, mut from, mut count) = (0, 0, 0);
        if trace {
            let base = self.hx_push64(PUSH_TRACE);
            from = self.hx_push(PUSH_FROM);
            count = self.hx_push(PUSH_COUNT);
            let entry = self.b.const_u32(layout.entry_dwords() as u32);
            let per = self.b.emit_res(OP_I_MUL, u32_ty, &[count, entry]);
            let one = self.b.const_u32(1);
            let per = self.b.emit_res(OP_I_ADD, u32_ty, &[per, one]);
            let per64 = self.b.emit_res(OP_U_CONVERT, u64_ty, &[per]);
            let c4 = self.b.const_u64(4);
            let bytes = self.b.emit_res(OP_I_MUL, u64_ty, &[per64, c4]);
            let off = self.b.emit_res(OP_I_MUL, u64_ty, &[slot, bytes]);
            track = self.b.emit_res(OP_I_ADD, u64_ty, &[base, off]);
        }

        for (k, &r) in layout.sgprs.iter().enumerate() {
            let at = self.hx_at(input, k as u32);
            let v = self.hx_load(at);
            self.write_sgpr(r, v);
        }
        let ns = layout.sgprs.len() as u32;
        for (k, &r) in layout.vgprs.iter().enumerate() {
            let first = self.b.const_u32(ns + 64 * k as u32);
            let index = self.b.emit_res(OP_I_ADD, u32_ty, &[first, lane]);
            let at = self.hx_at_dyn(input, index);
            let v = self.hx_load(at);
            self.write_vgpr_raw(r, v);
        }

        let bool_ty = self.b.ty_bool();
        if self.lds_dwords > 0 {
            let lanes = self.b.const_u32(if self.wave64 { 64 } else { 32 });
            let total = self.b.const_u32(self.lds_dwords);
            let at = self.b.local_var_init(u32_ty, zero);
            self.b.store(at, lane);
            let (head, body, cont, merge) = (self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id(), self.b.alloc_id());
            self.b.branch(head);
            self.b.label(head);
            let k = self.b.load(u32_ty, at);
            let more = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[k, total]);
            self.b.loop_merge(merge, cont);
            self.b.branch_cond(more, body, merge);
            self.b.label(body);
            let lds = self.lds_var();
            let ptr_ty = self.b.ty_ptr(SC_WORKGROUP, u32_ty);
            let slot = self.b.access_chain(ptr_ty, lds, &[k]);
            self.b.store(slot, zero);
            self.b.branch(cont);
            self.b.label(cont);
            let next = self.b.emit_res(OP_I_ADD, u32_ty, &[k, lanes]);
            self.b.store(at, next);
            self.b.branch(head);
            self.b.label(merge);
            let wg = self.b.const_u32(SCOPE_WORKGROUP);
            let sem = self.b.const_u32(MEM_SEM_ACQUIRE_RELEASE | MEM_SEM_WORKGROUP_MEMORY);
            self.b.emit(OP_CONTROL_BARRIER, &[wg, wg, sem]);
            self.invalidate_cache();
        }
        let lo = self.read_sgpr(126);
        let hi = if self.wave64 { self.read_sgpr(127) } else { zero };
        let c32 = self.b.const_u32(32);
        let c31 = self.b.const_u32(31);
        let low_half = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[lane, c32]);
        let word = self.b.select(u32_ty, low_half, lo, hi);
        let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c31]);
        let (shift, mask) = if self.opts.stage == super::ShaderStage::Pixel {
            let quad = self.b.const_u32(28);
            (self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bit, quad]), self.b.const_u32(15))
        } else {
            (bit, self.b.const_u32(1))
        };
        let moved = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[word, shift]);
        let picked = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[moved, mask]);
        let exists = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[picked, zero]);
        let body = self.b.alloc_id();
        let leave = self.b.alloc_id();
        self.b.selection_merge(body);
        self.b.branch_cond(exists, body, leave);
        self.b.label(leave);
        self.b.ret();
        self.b.label(body);
        self.invalidate_cache();

        if self.lane_regs.values().any(|r| !r.pure) {
            let lo_var = self.b.local_var_init(u32_ty, zero);
            let hi_var = self.b.local_var_init(u32_ty, zero);
            let lo = self.read_sgpr(126);
            let hi = if self.wave64 { self.read_sgpr(127) } else { zero };
            self.b.store(lo_var, lo);
            self.b.store(hi_var, hi);
            self.lane_live = Some((lo_var, hi_var));
        }
        let mut slots: Vec<(u8, u8)> = Vec::new();
        for blk in &self.cfg.blocks {
            for inst in &blk.insts {
                let Fields::Valu(v) = inst.fields(self.wave64) else {
                    continue;
                };
                let pair = match inst.name() {
                    Some("v_writelane_b32") => match v.dst {
                        Some(Operand::Vector { reg, .. }) => const_lane(&v.src[1], self.wave64).map(|l| (reg, l)),
                        _ => None,
                    },
                    Some("v_readlane_b32") => match v.src[0] {
                        Operand::Vector { reg, .. } => const_lane(&v.src[1], self.wave64).map(|l| (reg, l)),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some((reg, l)) = pair
                    && self.lane_regs.contains_key(&reg)
                    && !slots.contains(&(reg, l))
                {
                    slots.push((reg, l));
                }
            }
        }
        for &(reg, l) in &slots {
            let var = self.lane_slot(reg, l);
            if let Some(k) = layout.vgprs.iter().position(|&r| r == reg) {
                let at = self.hx_at(input, ns + 64 * k as u32 + u32::from(l));
                let v = self.hx_load(at);
                self.b.store(var, v);
            }
        }

        let st = self.harness.as_mut().expect("harness mode");
        st.lane = lane;
        st.input = input;
        st.out = out;
        st.track = track;
        st.from = from;
        st.count = count;
        st.budget = budget;
        st.side = side;
        st.loaded = loaded;
        st.visits = visits;
        st.low = low;
        st.high = high;
        st.trash = trash;
        st.strayed = strayed;
        st.slots = slots;
    }

    fn harness_group(&mut self) -> u32 {
        let uvec3_ty = self.b.ty_uvec3();
        let ptr_ty = self.b.ty_ptr(SC_INPUT, uvec3_ty);
        let var = self.b.global_var(ptr_ty, SC_INPUT);
        self.b.decorate(var, DEC_BUILTIN, &[BUILTIN_WORKGROUP_ID]);
        self.b.add_interface_var(var);
        self.b.load(uvec3_ty, var)
    }

    fn harness_vgpr(&mut self, reg: u8) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let mut v = self.read_vgpr(reg);
        if self.lane_regs.get(&reg).is_some_and(|r| r.pure) {
            let lane = self.hx().lane;
            let slots: Vec<u8> = self.hx().slots.iter().filter(|s| s.0 == reg).map(|s| s.1).collect();
            for l in slots {
                let var = self.lane_slot(reg, l);
                let held = self.b.load(u32_ty, var);
                let k = self.b.const_u32(u32::from(l));
                let mine = self.b.emit_res(OP_I_EQUAL, bool_ty, &[lane, k]);
                v = self.b.select(u32_ty, mine, held, v);
            }
        }
        v
    }

    fn harness_state(&mut self, base: u32) {
        let u32_ty = self.b.ty_u32();
        let layout = self.hx().layout.clone();
        for (k, &r) in layout.sgprs.iter().enumerate() {
            let v = self.read_sgpr(r);
            let at = self.hx_at(base, k as u32);
            self.hx_store(at, v);
        }
        let ns = layout.sgprs.len() as u32;
        let scc = self.read_scc();
        let one = self.b.const_u32(1);
        let zero = self.b.const_u32(0);
        let scc = self.b.select(u32_ty, scc, one, zero);
        let at = self.hx_at(base, ns);
        self.hx_store(at, scc);
        for (k, &r) in layout.vgprs.iter().enumerate() {
            let v = self.harness_vgpr(r);
            let at = self.hx_at(base, ns + 1 + k as u32);
            self.hx_store(at, v);
        }
    }

    pub(crate) fn harness_finish(&mut self) {
        let u32_ty = self.b.ty_u32();
        let layout = self.hx().layout.clone();
        let (out, side, budget, visits, track, trace) = {
            let st = self.hx();
            (st.out, st.side, st.budget, st.visits, st.track, st.trace)
        };
        self.harness_state(out);
        let tail = layout.lane_dwords() as u32 - 3;
        let strayed = self.hx().strayed;
        let w = self.b.load(u32_ty, strayed);
        let at = self.hx_at(out, tail + 2);
        self.hx_store(at, w);
        let s = self.b.load(u32_ty, side);
        let at = self.hx_at(out, tail);
        self.hx_store(at, s);
        let b = self.b.load(u32_ty, budget);
        let at = self.hx_at(out, tail + 1);
        self.hx_store(at, b);
        if trace {
            let n = self.b.load(u32_ty, visits);
            self.hx_store(track, n);
        }
        self.b.ret();
    }

    pub(crate) fn harness_span(&mut self, addr: u32, bytes: u64) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let (low, high, trash, strayed) = {
            let st = self.hx();
            (st.low, st.high, st.trash, st.strayed)
        };
        if low == 0 {
            return addr;
        }
        let within = self.b.emit_res(OP_I_SUB, u64_ty, &[addr, low]);
        let size = self.b.emit_res(OP_I_SUB, u64_ty, &[high, low]);
        let tail = self.b.const_u64(bytes - 4);
        let last = self.b.emit_res(OP_I_ADD, u64_ty, &[within, tail]);
        let first_in = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[within, size]);
        let last_in = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[last, size]);
        let inside = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[first_in, last_in]);
        let old = self.b.load(u32_ty, strayed);
        let here = self.b.const_u32(crate::harness::STRAY | self.at);
        let zero = self.b.const_u32(0);
        let mark = self.b.select(u32_ty, inside, zero, here);
        let fresh = self.b.emit_res(OP_I_EQUAL, bool_ty, &[old, zero]);
        let new = self.b.select(u32_ty, fresh, mark, old);
        self.b.store(strayed, new);
        let c63 = self.b.const_u64(63);
        let offset = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[addr, c63]);
        let dump = self.b.emit_res(OP_I_ADD, u64_ty, &[trash, offset]);
        self.b.select(u64_ty, inside, addr, dump)
    }

    pub(crate) fn harness_window(&self) -> Option<(u32, u32)> {
        let st = self.hx();
        (st.low != 0).then_some((st.low, st.high))
    }

    pub(crate) fn harness_fence(&mut self, addr: u32) -> u32 {
        self.harness_span(addr, 4)
    }

    pub(crate) fn harness_tick(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let var = self.hx().budget;
        let left = self.b.load(u32_ty, var);
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let ok = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[left, zero]);
        let less = self.b.emit_res(OP_I_SUB, u32_ty, &[left, one]);
        let next = self.b.select(u32_ty, ok, less, zero);
        self.b.store(var, next);
        ok
    }

    pub(crate) fn harness_fine(&self, blk: &BasicBlock) -> bool {
        self.harness.as_ref().is_some_and(|h| h.trace && h.block == Some(blk.id as u32))
    }

    pub(crate) fn harness_trace(&mut self, blk: &BasicBlock) {
        if self.hx().block.is_some() {
            return;
        }
        if let Some(last) = blk.insts.last() {
            self.harness_mark(blk.id as u32, last.offset as u32);
        }
    }

    pub(crate) fn harness_mark(&mut self, id: u32, offset: u32) {
        if !self.hx().trace {
            return;
        }
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let (visits, track, from, count) = {
            let st = self.hx();
            (st.visits, st.track, st.from, st.count)
        };
        let entry = self.hx().layout.entry_dwords() as u32;
        self.harness.as_mut().expect("harness mode").points.push((id, offset));
        let n = self.b.load(u32_ty, visits);
        let one = self.b.const_u32(1);
        let next = self.b.emit_res(OP_I_ADD, u32_ty, &[n, one]);
        self.b.store(visits, next);
        let rel = self.b.emit_res(OP_I_SUB, u32_ty, &[n, from]);
        let inside = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[rel, count]);
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(inside, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        let size = self.b.const_u32(entry);
        let at = self.b.emit_res(OP_I_MUL, u32_ty, &[rel, size]);
        let at = self.b.emit_res(OP_I_ADD, u32_ty, &[at, one]);
        let base = self.hx_at_dyn(track, at);
        let id = self.b.const_u32(id);
        self.hx_store(base, id);
        let state = self.hx_at(base, 1);
        self.harness_state(state);
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        self.invalidate_cache();
    }

    pub(crate) fn harness_export(&mut self, target: u8, src: [Option<Operand>; 4]) {
        let layout = &self.hx().layout;
        let Some(slot) = layout.targets.iter().position(|&t| t == target) else {
            return;
        };
        let first = (layout.sgprs.len() + 1 + layout.vgprs.len() + 5 * slot) as u32;
        let out = self.hx().out;
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let values: Vec<u32> = src
            .iter()
            .map(|s| match s {
                Some(op) => self.read_op_u32(op),
                None => zero,
            })
            .collect();
        self.emit_guarded(|ctx| {
            for (c, &v) in values.iter().enumerate() {
                let at = ctx.hx_at(out, first + c as u32);
                ctx.hx_store(at, v);
            }
            let at = ctx.hx_at(out, first + 4);
            ctx.hx_store(at, one);
        });
    }

    pub(crate) fn harness_image(&mut self, inst: &Instruction, name: &str, data: Operand, addr: &[Operand], rsrc: Operand, sampler: Option<Operand>) {
        let Operand::Vector { reg: d, dwords: n } = data else {
            return;
        };
        let u32_ty = self.b.ty_u32();
        let mut h = self.b.const_u32(fold_const(IMAGE_SEED, inst.offset as u32));
        for op in [Some(rsrc), sampler].into_iter().flatten() {
            if let Operand::Scalar { code, dwords } = op {
                for k in 0..dwords {
                    let w = self.read_sgpr(code + k);
                    h = self.hx_fold(h, w);
                }
            }
        }
        for op in addr {
            if let Operand::Vector { reg, dwords } = *op {
                for k in 0..dwords {
                    let w = self.read_vgpr(reg.wrapping_add(k));
                    h = self.hx_fold(h, w);
                }
            }
        }
        let writes = name.starts_with("image_store");
        let atomic = name.starts_with("image_atomic");
        let glc = inst.words[0] >> 13 & 1 == 1;
        if writes || atomic {
            let mut w = h;
            for k in 0..n {
                let x = self.read_vgpr(d.wrapping_add(k));
                w = self.hx_fold(w, x);
            }
            let mixed = self.hx_mix(w);
            let side = self.hx().side;
            self.emit_guarded(|ctx| {
                let old = ctx.b.load(u32_ty, side);
                let new = ctx.b.emit_res(OP_BITWISE_XOR, u32_ty, &[old, mixed]);
                ctx.b.store(side, new);
            });
            if writes || !glc {
                return;
            }
        }
        if let Some(table) = self.hx().loads {
            // The lane's next dwords of the table, as many as the instruction loads; the count moves
            // on only in lanes EXEC has on, as the reference's `Host::recorded` does.
            let (lane, loaded) = (self.hx().lane, self.hx().loaded);
            let table = self.b.const_u64(table);
            let per = self.b.const_u32(crate::harness::LOADS_PER_LANE);
            let row = self.b.emit_res(OP_I_MUL, u32_ty, &[lane, per]);
            let done = self.b.load(u32_ty, loaded);
            let first = self.b.emit_res(OP_I_ADD, u32_ty, &[row, done]);
            for k in 0..n {
                let c = self.b.const_u32(u32::from(k));
                let at = self.b.emit_res(OP_I_ADD, u32_ty, &[first, c]);
                let addr = self.hx_at_dyn(table, at);
                let v = self.hx_load(addr);
                self.write_vgpr(d.wrapping_add(k), v);
            }
            let step = self.b.const_u32(u32::from(n));
            let next = self.b.emit_res(OP_I_ADD, u32_ty, &[done, step]);
            self.emit_guarded(|ctx| ctx.b.store(loaded, next));
            return;
        }
        for k in 0..n {
            let c = self.b.const_u32(u32::from(k));
            let hk = self.b.emit_res(OP_I_ADD, u32_ty, &[h, c]);
            let v = self.hx_unit(hk);
            self.write_vgpr(d.wrapping_add(k), v);
        }
    }

    pub(crate) fn harness_interp(&mut self, name: &str, fields: &Fields) {
        let u32_ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let (d, attr, chan, half, kind, coord, acc, high_dst) = match fields {
            Fields::Vintrp { dst: Operand::Vector { reg: d, .. }, src, attr: Operand::Attr { index, chan, .. } } => match (name, src) {
                ("v_interp_mov_f32", Operand::Const(p)) => (*d, *index, *chan, None, 3 + u32::from(*p), None, None, false),
                ("v_interp_p2_f32", Operand::Vector { reg, .. }) => (*d, *index, *chan, None, 2, Some(*reg), Some(*d), false),
                (_, Operand::Vector { reg, .. }) => (*d, *index, *chan, None, 1, Some(*reg), None, false),
                _ => return,
            },
            Fields::Valu(v) => {
                let (Some(Operand::Vector { reg: d, .. }), Some(Operand::Attr { index, chan, high })) = (v.dst, v.src.first()) else {
                    return;
                };
                let reg = |o: Option<&Operand>| match o {
                    Some(Operand::Vector { reg, .. }) => Some(*reg),
                    _ => None,
                };
                let kind = if name == "v_interp_p2_f16" { 2 } else { 1 };
                (d, *index, *chan, Some(*high), kind, reg(v.src.get(1)), reg(v.src.get(2)), v.opsel & 8 != 0)
            }
            _ => return,
        };
        let tag = match half {
            None => 0,
            Some(false) => 1 << 24,
            Some(true) => 2 << 24,
        };
        let seed = fold_const(INTERP_SEED, u32::from(attr) | u32::from(chan) << 8 | kind << 16 | tag);
        let mut h = self.b.const_u32(seed);
        let c = match coord {
            Some(r) => self.read_vgpr(r),
            None => self.hx_push(PUSH_ZERO),
        };
        h = self.hx_fold(h, c);
        let a = match acc {
            Some(r) => self.read_vgpr(r),
            None => zero,
        };
        h = self.hx_fold(h, a);
        let mut value = self.hx_unit(h);
        if half.is_some() && kind == 2 {
            // In the program's half rounding mode, as the reference rounds: RADV's packHalf2x16 always rounds toward zero.
            let (f32_ty, u16_ty) = (self.b.ty_f32(), self.b.ty_u16());
            let f = self.b.bitcast(f32_ty, value);
            let h = self.half_of_f32(f);
            let bits = self.b.bitcast(u16_ty, h);
            let packed = self.b.emit_res(OP_U_CONVERT, u32_ty, &[bits]);
            let old = self.read_vgpr(d);
            value = if high_dst {
                let low = self.b.const_u32(0xFFFF);
                let keep = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, low]);
                let c16 = self.b.const_u32(16);
                let up = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[packed, c16]);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[keep, up])
            } else {
                let high = self.b.const_u32(0xFFFF_0000);
                let keep = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, high]);
                self.b.emit_res(OP_BITWISE_OR, u32_ty, &[keep, packed])
            };
        }
        self.write_vgpr(d, value);
    }
}
