
use super::lower::LoweringCtx;
use super::ops::*;

const MISS: u32 = u32::MAX;
const BOX16: u32 = 4;
const BOX32: u32 = 5;
const CORNERS: [[usize; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];
/// Blocks of the runtime's counters of a lowered walk, while it is counted
/// (`ShaderOptions::ray_diag_counter`): the walk of a program at a site has a block, chosen from the
/// program's id and the site's offset with no registry, so that a precompile step and the title (two
/// processes; a translated shader carries the block's address in it) pick the same one.
pub const RAY_DIAG_BLOCKS: u64 = 32749;
pub const RAY_DIAG_BLOCK: u64 = 256;
/// The cell's address is the option's low bytes, the walking program's id the rest.
const RAY_DIAG_CELL: u64 = (1 << 40) - 1;
/// One node test in this many is counted.
const RAY_DIAG_EVERY: u32 = 256;

/// Words of a block: the node tests so far and the most a window asks for, ten counts, the first
/// ray's flag, then what the window keeps of one box node and of one ray, the runtime's switch, and
/// the box tests of rays that go anywhere.
const RAY_DIAG_TESTS: u64 = 0;
const RAY_DIAG_ASKED: u64 = 1;
const RAY_DIAG_RAY_FLAG: u64 = 12;
const RAY_DIAG_FORCE: u64 = 30;
const RAY_DIAG_LIVE_BOX: u64 = 31;

/// The block the walk of a program of this id counts its site at this offset in.
pub fn ray_diag_site_block(program: u32, site: u32) -> u64 {
    (u64::from(program).wrapping_mul(2_654_435_761) ^ u64::from(site).wrapping_mul(4_050_331_673)) % RAY_DIAG_BLOCKS
}

impl LoweringCtx<'_> {
    pub(crate) fn lowered_intersect(
        &mut self,
        desc: [u32; 4],
        node: u32,
        tmax: u32,
        origin: u32,
        dir: u32,
        inv_dir: u32,
        site: usize,
    ) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let f32_ty = self.b.ty_f32();
        let vec3_ty = self.b.ty_vec3_f32();
        let uvec4_ty = self.b.ty_uvec4();

        let at = self.node_address(desc, node);
        let low = self.b.emit_res(OP_U_CONVERT, u32_ty, &[node]);
        let seven = self.b.const_u32(7);
        let kind = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[low, seven]);
        let args = [at, kind, tmax, origin, dir, inv_dir];
        // Site-16459 causality probe (env-gated; see fix_16459.py):
        // negate dir+inv only at the inner-walk intersect (0xe88).
        let args = if site == 0xe88
            && std::env::var_os("PENGVIN_RAY_INNER_FLIP")
                .is_some_and(|v| !v.is_empty() && v != "0")
        {
            let flip = |ctx: &mut Self, v: u32| -> u32 {
                let e0 = ctx.b.composite_extract(f32_ty, v, 0);
                let c0 = ctx.b.emit_res(OP_F_NEGATE, f32_ty, &[e0]);
                let e1 = ctx.b.composite_extract(f32_ty, v, 1);
                let c1 = ctx.b.emit_res(OP_F_NEGATE, f32_ty, &[e1]);
                let e2 = ctx.b.composite_extract(f32_ty, v, 2);
                let c2 = ctx.b.emit_res(OP_F_NEGATE, f32_ty, &[e2]);
                ctx.b.composite_construct(vec3_ty, &[c0, c1, c2])
            };
            [at, kind, tmax, origin, flip(self, dir), flip(self, inv_dir)]
        } else {
            args
        };
        let counted = self.ray_diag_site(site);
        if self.harness.is_some() {
            return self.lowered_node(args, counted);
        }
        let function = match self.ray_nodes_fn {
            Some(function) => function,
            None => {
                self.invalidate_cache();
                let mut params = vec![u64_ty, u32_ty, f32_ty, vec3_ty, vec3_ty, vec3_ty];
                if counted != 0 {
                    params.push(u64_ty);
                }
                let (interrupted, params) =
                    self.b
                        .begin_helper_function(uvec4_ty, &params, FUNC_CONTROL_NONE);
                let found = self.lowered_node(
                    params[..6].try_into().expect("six parameters"),
                    params.get(6).copied().unwrap_or(0),
                );
                self.b.ret_val(found);
                let function = self.b.end_helper_function(interrupted);
                self.b.name(function, "ray_nodes_intersect");
                self.invalidate_cache();
                self.ray_nodes_fn = Some(function);
                function
            }
        };
        if counted == 0 {
            self.b.func_call(uvec4_ty, function, &args)
        } else {
            let mut with = args.to_vec();
            with.push(counted);
            self.b.func_call(uvec4_ty, function, &with)
        }
    }

    /// The address of this node test's site's block while the walk is counted, else 0: the runtime's
    /// cell is in `ShaderOptions::ray_diag_counter`, with the walking program's id above it, and each
    /// of the program's walks has a block of its own.
    fn ray_diag_site(&mut self, site: usize) -> u32 {
        let packed = if self.harness.is_some() { 0 } else { self.opts.ray_diag_counter.unwrap_or(0) };
        if packed == 0 {
            return 0;
        }
        let program = u32::try_from(packed >> 40).expect("a program's id above the cell");
        let block = ray_diag_site_block(program, site as u32);
        self.b.const_u64((packed & RAY_DIAG_CELL) + block * RAY_DIAG_BLOCK)
    }

    /// The address of one of the block's words (`diag` is the block's).
    fn ray_diag_ptr(&mut self, diag: u32, slot: u64) -> u32 {
        let u64_ty = self.b.ty_u64();
        let off = self.b.const_u64(4 * slot);
        let at = self.b.emit_res(OP_I_ADD, u64_ty, &[diag, off]);
        self.title_word(at)
    }

    fn ray_diag_add(&mut self, diag: u32, slot: u64, value: u32) {
        let u32_ty = self.b.ty_u32();
        let ptr = self.ray_diag_ptr(diag, slot);
        let scope = self.b.const_u32(SCOPE_DEVICE);
        let order = self.b.const_u32(MEM_SEM_NONE);
        self.b.emit_res(OP_ATOMIC_I_ADD, u32_ty, &[ptr, scope, order, value]);
    }

    /// Counts the node in `slot` when `yes`: an add of 1 or of 0, so that no branch is taken.
    fn ray_diag_count(&mut self, diag: u32, slot: u64, yes: u32) {
        let u32_ty = self.b.ty_u32();
        let one = self.b.const_u32(1);
        let zero = self.b.const_u32(0);
        let value = self.b.select(u32_ty, yes, one, zero);
        self.ray_diag_add(diag, slot, value);
    }

    /// Puts `value` in `slot`: what the window keeps of one node and one ray.
    fn ray_diag_set(&mut self, diag: u32, slot: u64, value: u32) {
        let u32_ty = self.b.ty_u32();
        let ptr = self.ray_diag_ptr(diag, slot);
        let scope = self.b.const_u32(SCOPE_DEVICE);
        let order = self.b.const_u32(MEM_SEM_NONE);
        self.b.emit_res(OP_ATOMIC_EXCHANGE, u32_ty, &[ptr, scope, order, value]);
    }

    /// Which of a site's node tests are counted while its walk is: one in [`RAY_DIAG_EVERY`], drawn by
    /// the test's own node and ray, so that the tests a frame asks for are spread over the window
    /// whatever their order.
    fn ray_diag_ticket(&mut self, at: u32, tmax: u32, origin: u32, dir: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let f32_ty = self.b.ty_f32();
        let c32 = self.b.const_u64(32);
        let at_hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[at, c32]);
        let at_hi = self.b.emit_res(OP_U_CONVERT, u32_ty, &[at_hi]);
        let at_lo = self.b.emit_res(OP_U_CONVERT, u32_ty, &[at]);
        let ox = self.b.composite_extract(f32_ty, origin, 0);
        let dy = self.b.composite_extract(f32_ty, dir, 1);
        let ox = self.b.bitcast(u32_ty, ox);
        let dy = self.b.bitcast(u32_ty, dy);
        let tmax = self.b.bitcast(u32_ty, tmax);
        let ka = self.b.const_u32(0x9E37_79B1);
        let kb = self.b.const_u32(0x85EB_CA77);
        let kc = self.b.const_u32(0xC2B2_AE3D);
        let kd = self.b.const_u32(0x27D4_EB2F);
        let a = self.b.emit_res(OP_I_MUL, u32_ty, &[at_lo, ka]);
        let b = self.b.emit_res(OP_I_MUL, u32_ty, &[at_hi, kb]);
        let c = self.b.emit_res(OP_I_MUL, u32_ty, &[ox, kc]);
        let d = self.b.emit_res(OP_I_MUL, u32_ty, &[dy, kd]);
        let h = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
        let h = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[h, c]);
        let h = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[h, d]);
        self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[h, tmax])
    }

    /// Opens the window's count of one node test that drew its ticket, while the block has counted
    /// fewer than it was asked for: the caller counts between this and `ray_diag_taken`, in a straight
    /// line.
    fn ray_diag_take(&mut self, diag: u32, ticket: u32) -> Option<u32> {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u32(0);
        let tests = self.ray_diag_ptr(diag, RAY_DIAG_TESTS);
        let counted = self.b.load_aligned(u32_ty, tests, 4);
        let asked_ptr = self.ray_diag_ptr(diag, RAY_DIAG_ASKED);
        let asked = self.b.load_aligned(u32_ty, asked_ptr, 4);
        let under = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[counted, asked]);
        let rest = self.b.const_u32(RAY_DIAG_EVERY - 1);
        let rest = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ticket, rest]);
        let drawn = self.b.emit_res(OP_I_EQUAL, bool_ty, &[rest, zero]);
        let take = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[drawn, under]);
        let take_lbl = self.b.alloc_id();
        let end_lbl = self.b.alloc_id();
        self.b.selection_merge(end_lbl);
        self.b.branch_cond(take, take_lbl, end_lbl);
        self.b.label(take_lbl);
        Some(end_lbl)
    }

    fn ray_diag_taken(&mut self, end_lbl: Option<u32>) {
        if let Some(end_lbl) = end_lbl {
            self.b.branch(end_lbl);
            self.b.label(end_lbl);
            self.invalidate_cache();
        }
    }

    /// One ray of the window and the node it was aimed at: the flag lets the first taker in.
    fn ray_diag_ray(&mut self, diag: u32, at: u32, kind: u32, tmax: u32, origin: u32, dir: u32, inv_dir: u32) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let f32_ty = self.b.ty_f32();
        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let scope = self.b.const_u32(SCOPE_DEVICE);
        let order = self.b.const_u32(MEM_SEM_NONE);
        let flag_ptr = self.ray_diag_ptr(diag, RAY_DIAG_RAY_FLAG);
        let flag = self.b.load_aligned(u32_ty, flag_ptr, 4);
        let clear = self.b.emit_res(OP_I_EQUAL, bool_ty, &[flag, zero]);
        let try_lbl = self.b.alloc_id();
        let try_end = self.b.alloc_id();
        self.b.selection_merge(try_end);
        self.b.branch_cond(clear, try_lbl, try_end);
        self.b.label(try_lbl);
        let ptr = self.ray_diag_ptr(diag, RAY_DIAG_RAY_FLAG);
        let prev = self.b.emit_res(OP_ATOMIC_EXCHANGE, u32_ty, &[ptr, scope, order, one]);
        let fresh = self.b.emit_res(OP_I_EQUAL, bool_ty, &[prev, zero]);
        let take_lbl = self.b.alloc_id();
        let take_end = self.b.alloc_id();
        self.b.selection_merge(take_end);
        self.b.branch_cond(fresh, take_lbl, take_end);
        self.b.label(take_lbl);
        let bits = |ctx: &mut Self, v: u32, c: u32| {
            let part = ctx.b.composite_extract(f32_ty, v, c);
            ctx.b.bitcast(u32_ty, part)
        };
        let tmax_bits = self.b.bitcast(u32_ty, tmax);
        self.ray_diag_set(diag, 17, tmax_bits);
        for c in 0..3u32 {
            let o = bits(self, origin, c);
            self.ray_diag_set(diag, 18 + u64::from(c), o);
            let d = bits(self, dir, c);
            self.ray_diag_set(diag, 21 + u64::from(c), d);
            let i = bits(self, inv_dir, c);
            self.ray_diag_set(diag, 24 + u64::from(c), i);
        }
        let c32 = self.b.const_u64(32);
        let hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[at, c32]);
        let hi = self.b.emit_res(OP_U_CONVERT, u32_ty, &[hi]);
        let lo = self.b.emit_res(OP_U_CONVERT, u32_ty, &[at]);
        self.ray_diag_set(diag, 27, lo);
        self.ray_diag_set(diag, 28, hi);
        self.ray_diag_set(diag, 29, kind);
        self.b.branch(take_end);
        self.b.label(take_end);
        self.b.branch(try_end);
        self.b.label(try_end);
        self.invalidate_cache();
    }

    fn ray_diag_live_bool(&mut self, tmax: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let bits = self.b.bitcast(u32_ty, tmax);
        let zero = self.b.const_u32(0);
        let nan = self.b.const_u32(0x7fc0_0000);
        let anywhere = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[zero, bits]);
        let finite = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[bits, nan]);
        self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[anywhere, finite])
    }

    /// One when the ray goes anywhere (its reach is a positive, finite-or-unbounded number), else
    /// nothing: added to a count, the count keeps to the rays that go anywhere.
    fn ray_diag_live(&mut self, tmax: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let live = self.ray_diag_live_bool(tmax);
        let one = self.b.const_u32(1);
        let zero = self.b.const_u32(0);
        self.b.select(u32_ty, live, one, zero)
    }

    fn ray_diag_nan(&mut self, ray: &Ray) -> u32 {
        let bool_ty = self.b.ty_bool();
        let mut any_nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[ray.tmax]);
        for c in 0..3 {
            let no = self.b.emit_res(OP_IS_NAN, bool_ty, &[ray.origin[c]]);
            let nd = self.b.emit_res(OP_IS_NAN, bool_ty, &[ray.dir[c]]);
            any_nan = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[any_nan, no]);
            any_nan = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[any_nan, nd]);
        }
        any_nan
    }

    fn ray_diag_null_and_nan(
        &mut self,
        diag: u32,
        at: u32,
        ray: &Ray,
        all_null: u32,
        guard: Option<u32>,
    ) -> (u32, u32) {
        let bool_ty = self.b.ty_bool();
        let low = self.b.const_u64(0x1_0000);
        let is_null = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[at, low]);
        let valid_at = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[is_null]);
        let live = self.ray_diag_live_bool(ray.tmax);
        let dead = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[live]);
        let not_all = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[all_null]);
        let nan_ray = self.ray_diag_nan(ray);
        let mut null_live = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_null, live]);
        let mut null_dead = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_null, dead]);
        let mut w_null = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_null, all_null]);
        let mut p_null = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_null, not_all]);
        let mut nan_c = nan_ray;
        if let Some(g) = guard {
            null_live = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[g, null_live]);
            null_dead = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[g, null_dead]);
            w_null = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[g, w_null]);
            p_null = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[g, p_null]);
            nan_c = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[g, nan_c]);
        }
        self.ray_diag_count(diag, 47, null_live);
        self.ray_diag_count(diag, 48, null_dead);
        self.ray_diag_count(diag, 49, w_null);
        self.ray_diag_count(diag, 50, p_null);
        self.ray_diag_count(diag, 51, nan_c);
        (valid_at, live)
    }

    /// A triangle's test, counted by kind 0..3, t_den sign, t<0/t>tmax rejects, and null/nan.
    fn ray_diag_triangle(
        &mut self,
        diag: u32,
        at: u32,
        kind: u32,
        hit: u32,
        ray: &Ray,
        all_null: u32,
        miss_t_neg: u32,
        miss_outside: u32,
    ) {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let one = self.b.const_u32(1);
        self.ray_diag_add(diag, RAY_DIAG_TESTS, one);
        self.ray_diag_add(diag, 52, one);
        let (valid_at, live) = self.ray_diag_null_and_nan(diag, at, ray, all_null, None);
        let live_word = self.ray_diag_live(ray.tmax);
        self.ray_diag_add(diag, 2, live_word);

        let distance = self.b.composite_extract(u32_ty, hit, 0);
        let distance = self.b.bitcast(f32_ty, distance);
        let missed = self.b.emit_res(OP_IS_INF, bool_ty, &[distance]);
        let found = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[missed]);
        self.ray_diag_count(diag, 3, found);

        let vl = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[valid_at, live]);
        for k in 0..4u32 {
            let kc = self.b.const_u32(k);
            let is_k = self.b.emit_res(OP_I_EQUAL, bool_ty, &[kind, kc]);
            let tk = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[vl, is_k]);
            let hk = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[tk, found]);
            self.ray_diag_count(diag, 32 + u64::from(k), tk);
            self.ray_diag_count(diag, 36 + u64::from(k), hk);
        }

        let det = self.b.composite_extract(u32_ty, hit, 1);
        let det = self.b.bitcast(f32_ty, det);
        let zero_f = self.b.const_f32(0.0);
        let det_pos = self.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[det, zero_f]);
        let det_neg = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[det, zero_f]);
        let vl_hit = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[vl, found]);
        let hit_pos = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[vl_hit, det_pos]);
        let hit_neg = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[vl_hit, det_neg]);
        self.ray_diag_count(diag, 42, hit_pos);
        self.ray_diag_count(diag, 43, hit_neg);

        let t_div = self.b.emit_res(OP_F_DIV, f32_ty, &[distance, det]);
        let gt_tmax = self.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[t_div, ray.tmax]);
        let hit_gt = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[vl_hit, gt_tmax]);
        self.ray_diag_count(diag, 44, hit_gt);

        let mt_neg = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[vl, miss_t_neg]);
        let mout = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[vl, miss_outside]);
        self.ray_diag_count(diag, 45, mt_neg);
        self.ray_diag_count(diag, 46, mout);
    }

    /// A box's test, counted among the rays that go anywhere when it is one.
    fn ray_diag_box(&mut self, diag: u32, at: u32, wide: u32, children: u32, tmax: u32) {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let one = self.b.const_u32(1);
        let zero = self.b.const_u32(0);
        let miss = self.b.const_u32(MISS);
        self.ray_diag_add(diag, RAY_DIAG_TESTS, one);
        let live = self.ray_diag_live(tmax);
        self.ray_diag_add(diag, RAY_DIAG_LIVE_BOX, live);
        let narrow = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[wide]);
        self.ray_diag_count(diag, 4, narrow);
        self.ray_diag_count(diag, 5, wide);
        let mut any = self.b.const_bool(false);
        let mut found_sum = zero;
        for k in 0..4u32 {
            let child = self.b.composite_extract(u32_ty, children, k);
            let found = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[child, miss]);
            any = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[any, found]);
            let one_found = self.b.select(u32_ty, found, one, zero);
            found_sum = self.b.emit_res(OP_I_ADD, u32_ty, &[found_sum, one_found]);
        }
        self.ray_diag_count(diag, 6, any);
        self.ray_diag_add(diag, 7, found_sum);
        let low = self.b.const_u64(0x1_0000);
        let low = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[at, low]);
        self.ray_diag_count(diag, 9, low);
        let w0 = self.node_word(at, 0);
        let w4 = self.node_word(at, 4);
        let zero_w0 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w0, zero]);
        let missed_w0 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w0, miss]);
        self.ray_diag_count(diag, 10, zero_w0);
        self.ray_diag_count(diag, 11, missed_w0);
        let c32 = self.b.const_u64(32);
        let hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[at, c32]);
        let hi = self.b.emit_res(OP_U_CONVERT, u32_ty, &[hi]);
        let lo = self.b.emit_res(OP_U_CONVERT, u32_ty, &[at]);
        self.ray_diag_set(diag, 13, lo);
        self.ray_diag_set(diag, 14, hi);
        self.ray_diag_set(diag, 15, w0);
        self.ray_diag_set(diag, 16, w4);
    }

    fn lowered_node(&mut self, [at, kind, tmax, origin, dir, inv_dir]: [u32; 6], diag: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();
        let uvec4_ty = self.b.ty_uvec4();
        let split = |ctx: &mut Self, v: u32| -> [u32; 3] {
            std::array::from_fn(|c| ctx.b.composite_extract(f32_ty, v, c as u32))
        };
        let ray = Ray {
            tmax,
            origin: split(self, origin),
            dir: split(self, dir),
            inv: split(self, inv_dir),
        };

        let miss = self.b.const_u32(MISS);
        let missed = self.b.const_composite(uvec4_ty, &[miss, miss, miss, miss]);
        let result = self.b.temp_var(uvec4_ty, missed);
        // Which of the site's node tests this one is while the walk is counted (nothing otherwise).
        let (ticket, all_null) = if diag == 0 {
            (0, 0)
        } else {
            self.b.add_capability(CAP_GROUP_NON_UNIFORM);
            self.b.add_capability(CAP_GROUP_NON_UNIFORM_VOTE);
            let low_chk = self.b.const_u64(0x1_0000);
            let is_null = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[at, low_chk]);
            let scope = self.b.const_u32(SCOPE_SUBGROUP);
            let all_null = self.b.emit_res(OP_GROUP_NON_UNIFORM_ALL, bool_ty, &[scope, is_null]);
            (self.ray_diag_ticket(at, tmax, origin, dir), all_null)
        };

        let four = self.b.const_u32(BOX16);
        let is_triangle = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[kind, four]);
        let triangle_lbl = self.b.alloc_id();
        let other_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(is_triangle, triangle_lbl, other_lbl);

        self.b.label(triangle_lbl);
        let (hit, miss_t_neg, miss_outside) = self.lowered_triangle(at, kind, &ray);
        if diag != 0 {
            if let Some(end) = self.ray_diag_take(diag, ticket) {
                self.ray_diag_ray(diag, at, kind, tmax, origin, dir, inv_dir);
                self.ray_diag_triangle(diag, at, kind, hit, &ray, all_null, miss_t_neg, miss_outside);
                self.ray_diag_taken(Some(end));
            }
        }
        self.b.store(result, hit);
        self.b.branch(merge_lbl);

        self.b.label(other_lbl);
        let five = self.b.const_u32(BOX32);
        let is_box16 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[kind, four]);
        let is_box32 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[kind, five]);
        let is_box = self
            .b
            .emit_res(OP_LOGICAL_OR, bool_ty, &[is_box16, is_box32]);
        let box_lbl = self.b.alloc_id();
        let box_merge = self.b.alloc_id();
        self.b.selection_merge(box_merge);
        self.b.branch_cond(is_box, box_lbl, box_merge);

        self.b.label(box_lbl);
        let children = self.lowered_box(at, is_box32, &ray);
        if diag != 0 {
            if let Some(end) = self.ray_diag_take(diag, ticket) {
                self.ray_diag_ray(diag, at, kind, tmax, origin, dir, inv_dir);
                self.ray_diag_box(diag, at, is_box32, children, tmax);
                let (valid_at, live) = self.ray_diag_null_and_nan(diag, at, &ray, all_null, None);
                let vl = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[valid_at, live]);
                let bdead = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[vl]);
                self.ray_diag_count(diag, 53, bdead);
                self.ray_diag_taken(Some(end));
            }
        }
        self.b.store(result, children);
        self.b.branch(box_merge);

        self.b.label(box_merge);
        if diag != 0 {
            if let Some(end) = self.ray_diag_take(diag, ticket) {
                self.ray_diag_ray(diag, at, kind, tmax, origin, dir, inv_dir);
                let other = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[is_box]);
                self.ray_diag_count(diag, RAY_DIAG_TESTS, other);
                self.ray_diag_count(diag, 8, other);
                let (valid_at, live) = self.ray_diag_null_and_nan(diag, at, &ray, all_null, Some(other));
                let vl = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[valid_at, live]);
                let ovl = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[other, vl]);
                let six = self.b.const_u32(6);
                let seven = self.b.const_u32(7);
                let is6 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[kind, six]);
                let is7 = self.b.emit_res(OP_I_EQUAL, bool_ty, &[kind, seven]);
                let k6 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[ovl, is6]);
                let k7 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[ovl, is7]);
                self.ray_diag_count(diag, 40, k6);
                self.ray_diag_count(diag, 41, k7);
                self.ray_diag_taken(Some(end));
            }
        }
        self.b.branch(merge_lbl);

        self.b.label(merge_lbl);
        self.invalidate_cache();
        let found = self.b.load(uvec4_ty, result);
        if diag == 0 {
            return found;
        }
        // The runtime's switch, set: every node answers "missed", and the walk ends at its first node.
        let force_ptr = self.ray_diag_ptr(diag, RAY_DIAG_FORCE);
        let force = self.b.load_aligned(u32_ty, force_ptr, 4);
        let zero = self.b.const_u32(0);
        let forced = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[force, zero]);
        self.b.select(uvec4_ty, forced, missed, found)
    }

    fn node_word(&mut self, at: u32, word: u64) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let at = if word == 0 {
            at
        } else {
            let offset = self.b.const_u64(4 * word);
            self.b.emit_res(OP_I_ADD, u64_ty, &[at, offset])
        };
        let ptr = if self.harness.is_some() {
            self.phys_ptr(at, u32_ty, 4)
        } else {
            self.title_ptr(at, u32_ty, 4, 4)
        };
        self.b.load_aligned(u32_ty, ptr, 4)
    }

    fn node_float(&mut self, at: u32, word: u64) -> u32 {
        let f32_ty = self.b.ty_f32();
        let bits = self.node_word(at, word);
        self.b.bitcast(f32_ty, bits)
    }

    fn lowered_box(&mut self, at: u32, wide: u32, ray: &Ray) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let vec2_ty = self.b.ty_vec2_f32();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();
        let u32_ptr = self.b.ty_ptr(SC_FUNCTION, u32_ty);
        let f32_ptr = self.b.ty_ptr(SC_FUNCTION, f32_ty);

        // NVIDIA's compiler inlines at every intersection (#1548).
        let words_ty = self.b.ty_array(u32_ty, 28);
        let none = self.b.const_null(words_ty);
        let words = self.b.temp_var(words_ty, none);
        let word = |ctx: &mut Self, k: u32| ctx.b.access_chain(u32_ptr, words, &[k]);
        let store_word = |ctx: &mut Self, k: u64| {
            let w = ctx.node_word(at, k);
            let k = ctx.b.const_u32(k as u32);
            let ptr = word(ctx, k);
            ctx.b.store(ptr, w);
        };
        for k in 0..16 {
            store_word(self, k);
        }
        let wide_lbl = self.b.alloc_id();
        let wide_merge = self.b.alloc_id();
        self.b.selection_merge(wide_merge);
        self.b.branch_cond(wide, wide_lbl, wide_merge);
        self.b.label(wide_lbl);
        for k in 16..28 {
            store_word(self, k);
        }
        self.b.branch(wide_merge);
        self.b.label(wide_merge);
        self.invalidate_cache();

        let miss = self.b.const_u32(MISS);
        let zero_f = self.b.const_f32(0.0);
        let inf = self.b.const_f32_bits(0x7F80_0000);
        let backs: [u32; 3] = std::array::from_fn(|c| self.ray_sign_negative(ray.inv[c]));
        let near_ty = self.b.ty_array(f32_ty, 4);
        let found_ty = self.b.ty_array(u32_ty, 4);
        let near_var = self.b.local_var(near_ty);
        let found_var = self.b.local_var(found_ty);

        let zero = self.b.const_u32(0);
        let index = self.b.temp_var(u32_ty, zero);
        let header = self.b.alloc_id();
        let body = self.b.alloc_id();
        let next = self.b.alloc_id();
        let done = self.b.alloc_id();
        self.b.branch(header);
        self.b.label(header);
        let i = self.b.load(u32_ty, index);
        let four = self.b.const_u32(4);
        let more = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[i, four]);
        self.b.loop_merge(done, next);
        self.b.branch_cond(more, body, done);

        self.b.label(body);
        let child_ptr = word(self, i);
        let child = self.b.load(u32_ty, child_ptr);
        let strided = |ctx: &mut Self, step: u32, k: u32| -> u32 {
            let step = ctx.b.const_u32(step);
            let k = ctx.b.const_u32(k);
            let at = ctx.b.emit_res(OP_I_MUL, u32_ty, &[i, step]);
            let at = ctx.b.emit_res(OP_I_ADD, u32_ty, &[at, k]);
            let ptr = word(ctx, at);
            ctx.b.load(u32_ty, ptr)
        };
        let corner = |ctx: &mut Self, high: u32, c: u32| -> u32 {
            let wide_word = strided(ctx, 6, 4 + 3 * high + c);
            let wide_value = ctx.b.bitcast(f32_ty, wide_word);
            let half_at = 6 * high + 2 * c;
            let half_word = strided(ctx, 3, 4 + half_at / 4);
            let pair = ctx.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[half_word]);
            let half_value = ctx.b.composite_extract(f32_ty, pair, (half_at % 4) / 2);
            ctx.b.select(f32_ty, wide, wide_value, half_value)
        };
        let mut enter = 0;
        let mut leave = 0;
        for c in 0..3 {
            let low = corner(self, 0, c as u32);
            let high = corner(self, 1, c as u32);
            let front_plane = self.b.select(f32_ty, backs[c], high, low);
            let back_plane = self.b.select(f32_ty, backs[c], low, high);
            let from = self.ray_slab(front_plane, ray.origin[c], ray.inv[c]);
            let to = self.ray_slab(back_plane, ray.origin[c], ray.inv[c]);
            enter = if c == 0 {
                from
            } else {
                self.b.glsl(f32_ty, GLSL_N_MAX, &[enter, from])
            };
            leave = if c == 0 {
                to
            } else {
                self.b.glsl(f32_ty, GLSL_N_MIN, &[leave, to])
            };
        }
        let entered = self.b.glsl(f32_ty, GLSL_N_MAX, &[enter, zero_f]);
        let real = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[child, miss]);
        let crossed = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[leave, enter]);
        let ahead = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[leave, zero_f]);
        let within = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN_EQUAL, bool_ty, &[entered, ray.tmax]);
        let hit = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[real, crossed]);
        let hit = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[hit, ahead]);
        let hit = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[hit, within]);
        let near = self.b.select(f32_ty, hit, entered, inf);
        let found = self.b.select(u32_ty, hit, child, miss);
        let near_ptr = self.b.access_chain(f32_ptr, near_var, &[i]);
        self.b.store(near_ptr, near);
        let found_ptr = self.b.access_chain(u32_ptr, found_var, &[i]);
        self.b.store(found_ptr, found);
        self.b.branch(next);

        self.b.label(next);
        let one = self.b.const_u32(1);
        let i = self.b.emit_res(OP_I_ADD, u32_ty, &[i, one]);
        self.b.store(index, i);
        self.b.branch(header);

        self.b.label(done);
        let mut near: [u32; 4] = std::array::from_fn(|k| {
            let k = self.b.const_u32(k as u32);
            let ptr = self.b.access_chain(f32_ptr, near_var, &[k]);
            self.b.load(f32_ty, ptr)
        });
        let mut found: [u32; 4] = std::array::from_fn(|k| {
            let k = self.b.const_u32(k as u32);
            let ptr = self.b.access_chain(u32_ptr, found_var, &[k]);
            self.b.load(u32_ty, ptr)
        });
        for (a, b) in [(0, 2), (1, 3), (0, 1), (2, 3), (1, 2)] {
            let miss_a = self.b.emit_res(OP_I_EQUAL, bool_ty, &[found[a], miss]);
            let miss_b = self.b.emit_res(OP_I_EQUAL, bool_ty, &[found[b], miss]);
            let only_a = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[miss_b]);
            let only_a = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[only_a, miss_a]);
            let same = self
                .b
                .emit_res(OP_LOGICAL_EQUAL, bool_ty, &[miss_a, miss_b]);
            let nearer = self
                .b
                .emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[near[b], near[a]]);
            let nearer = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[same, nearer]);
            let swap = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[only_a, nearer]);
            let (na, nb) = (near[a], near[b]);
            near[a] = self.b.select(f32_ty, swap, nb, na);
            near[b] = self.b.select(f32_ty, swap, na, nb);
            let (fa, fb) = (found[a], found[b]);
            found[a] = self.b.select(u32_ty, swap, fb, fa);
            found[b] = self.b.select(u32_ty, swap, fa, fb);
        }
        self.b.composite_construct(uvec4_ty, &found)
    }

    fn ray_slab(&mut self, plane: u32, origin: u32, inv: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let from = self.b.emit_res(OP_F_NEGATE, f32_ty, &[origin]);
        let sum = self.b.emit_res(OP_F_ADD, f32_ty, &[plane, from]);
        let part = self.b.emit_res(OP_F_SUB, f32_ty, &[sum, plane]);
        let kept = self.b.emit_res(OP_F_SUB, f32_ty, &[sum, part]);
        let lost_a = self.b.emit_res(OP_F_SUB, f32_ty, &[plane, kept]);
        let lost_b = self.b.emit_res(OP_F_SUB, f32_ty, &[from, part]);
        let lost = self.b.emit_res(OP_F_ADD, f32_ty, &[lost_a, lost_b]);
        let from = self.ray_toward_zero(sum, lost, [plane, from]);

        let product = self.b.emit_res(OP_F_MUL, f32_ty, &[from, inv]);
        let a = self.ray_exponent_zero(from);
        let b = self.ray_exponent_zero(inv);
        let scaled = self.b.emit_res(OP_F_MUL, f32_ty, &[a, b]);
        let unscaled = self.b.emit_res(OP_F_NEGATE, f32_ty, &[scaled]);
        let lost = self.b.glsl(f32_ty, GLSL_FMA, &[a, b, unscaled]);
        self.ray_toward_zero(product, lost, [from, inv])
    }

    fn ray_exponent_zero(&mut self, x: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let size = self.b.glsl(f32_ty, GLSL_F_ABS, &[x]);
        let smallest = self.b.const_f32(f32::MIN_POSITIVE);
        let tiny = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[size, smallest]);
        let up = self.b.const_f32(2f32.powi(64));
        let raised = self.b.emit_res(OP_F_MUL, f32_ty, &[x, up]);
        let x = self.b.select(f32_ty, tiny, raised, x);
        let bits = self.b.bitcast(u32_ty, x);
        let keep = self.b.const_u32(0x807F_FFFF);
        let bits = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, keep]);
        let one = self.b.const_u32(0x3F80_0000);
        let bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[bits, one]);
        self.b.bitcast(f32_ty, bits)
    }

    fn ray_toward_zero(&mut self, rounded: u32, lost: u32, inputs: [u32; 2]) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_f32(0.0);
        let lost_up = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[lost, zero]);
        let lost_down = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[lost, zero]);
        let up = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[rounded, zero]);
        let down = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[rounded, zero]);
        let away_up = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[up, lost_down]);
        let away_down = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[down, lost_up]);
        let away = self
            .b
            .emit_res(OP_LOGICAL_OR, bool_ty, &[away_up, away_down]);
        let huge = self.b.emit_res(OP_IS_INF, bool_ty, &[rounded]);
        let bounded = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[huge]);
        let away = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[away, bounded]);
        let bits = self.b.bitcast(u32_ty, rounded);
        let one = self.b.const_u32(1);
        let closer = self.b.emit_res(OP_I_SUB, u32_ty, &[bits, one]);
        let bits = self.b.select(u32_ty, away, closer, bits);

        let a_inf = self.b.emit_res(OP_IS_INF, bool_ty, &[inputs[0]]);
        let b_inf = self.b.emit_res(OP_IS_INF, bool_ty, &[inputs[1]]);
        let any_inf = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[a_inf, b_inf]);
        let finite = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[any_inf]);
        let overflow = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[huge, finite]);
        let sign = self.b.const_u32(0x8000_0000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, sign]);
        let largest = self.b.const_u32(0x7F7F_FFFF);
        let largest = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, largest]);
        let bits = self.b.select(u32_ty, overflow, largest, bits);
        self.b.bitcast(f32_ty, bits)
    }

    fn ray_sign_negative(&mut self, x: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let bits = self.b.bitcast(u32_ty, x);
        let sign = self.b.const_u32(0x8000_0000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, sign]);
        let zero = self.b.const_u32(0);
        self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[sign, zero])
    }

    fn ray_settled(&mut self, x: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let bits = self.b.bitcast(u32_ty, x);
        let zero_f = self.b.const_f32(0.0);
        let zero = self.b.const_u32(0);
        let is_zero = self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[x, zero_f]);
        let bits = self.b.select(u32_ty, is_zero, zero, bits);
        let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[x]);
        let canonical = self.b.const_u32(0xFFC0_0000);
        self.b.select(u32_ty, nan, canonical, bits)
    }

    fn lowered_triangle(&mut self, at: u32, kind: u32, ray: &Ray) -> (u32, u32, u32) {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();

        let vertices: Vec<[u32; 3]> = (0..5)
            .map(|v| std::array::from_fn(|c| self.node_float(at, (3 * v + c) as u64)))
            .collect();
        let ids = self.node_word(at, 15);
        let kinds: [u32; 4] = std::array::from_fn(|k| {
            let k = self.b.const_u32(k as u32);
            self.b.emit_res(OP_I_EQUAL, bool_ty, &[kind, k])
        });
        let corners: [[u32; 3]; 3] = std::array::from_fn(|j| {
            std::array::from_fn(|c| {
                let mut v = vertices[CORNERS[3][j]][c];
                for k in (0..3).rev() {
                    v = self
                        .b
                        .select(f32_ty, kinds[k], vertices[CORNERS[k][j]][c], v);
                }
                v
            })
        });
        let eight = self.b.const_u32(8);
        let shift = self.b.emit_res(OP_I_MUL, u32_ty, &[kind, eight]);
        let id = self
            .b
            .emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[ids, shift]);

        let fsub = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_F_SUB, f32_ty, &[a, b]);
        let fmul = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_F_MUL, f32_ty, &[a, b]);
        let fadd = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_F_ADD, f32_ty, &[a, b]);
        let and = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[a, b]);
        let or = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_LOGICAL_OR, bool_ty, &[a, b]);
        let not = |ctx: &mut Self, a: u32| ctx.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[a]);
        let zero_f = self.b.const_f32(0.0);

        let mut unusable = self.b.emit_res(OP_IS_NAN, bool_ty, &[ray.tmax]);
        for c in 0..3 {
            let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[ray.origin[c]]);
            let inf = self.b.emit_res(OP_IS_INF, bool_ty, &[ray.origin[c]]);
            unusable = or(self, unusable, nan);
            unusable = or(self, unusable, inf);
            for x in [ray.dir[c], ray.inv[c]] {
                let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[x]);
                unusable = or(self, unusable, nan);
            }
        }

        let d = ray.dir;
        let wide: [u32; 3] = std::array::from_fn(|c| self.b.glsl(f32_ty, GLSL_F_ABS, &[d[c]]));
        let ge = |ctx: &mut Self, a: u32, b: u32| {
            ctx.b
                .emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[a, b])
        };
        let x_over_y = ge(self, wide[0], wide[1]);
        let x_over_z = ge(self, wide[0], wide[2]);
        let y_over_z = ge(self, wide[1], wide[2]);
        let kz_x = and(self, x_over_y, x_over_z);
        let not_x_over_y = not(self, x_over_y);
        let kz_y = and(self, not_x_over_y, y_over_z);
        let pick = |ctx: &mut Self, v: [u32; 3], shift: usize| {
            let on_z = v[(2 + shift) % 3];
            let on_y = ctx.b.select(f32_ty, kz_y, v[(1 + shift) % 3], on_z);
            ctx.b.select(f32_ty, kz_x, v[shift % 3], on_y)
        };

        let from: [[u32; 3]; 3] = std::array::from_fn(|k| {
            std::array::from_fn(|c| fsub(self, corners[k][c], ray.origin[c]))
        });
        let dz = pick(self, d, 0);
        let dx = pick(self, d, 1);
        let dy = pick(self, d, 2);
        let fz: [u32; 3] = std::array::from_fn(|k| pick(self, from[k], 0));
        let fx: [u32; 3] = std::array::from_fn(|k| pick(self, from[k], 1));
        let fy: [u32; 3] = std::array::from_fn(|k| pick(self, from[k], 2));
        let x: [u32; 3] = std::array::from_fn(|k| {
            let a = fmul(self, fx[k], dz);
            let b = fmul(self, dx, fz[k]);
            fsub(self, a, b)
        });
        let y: [u32; 3] = std::array::from_fn(|k| {
            let a = fmul(self, fy[k], dz);
            let b = fmul(self, dy, fz[k]);
            fsub(self, a, b)
        });
        let cross = |ctx: &mut Self, i: usize, j: usize| {
            let a = fmul(ctx, x[i], y[j]);
            let b = fmul(ctx, y[i], x[j]);
            fsub(ctx, a, b)
        };
        let u = cross(self, 2, 1);
        let v = cross(self, 0, 2);
        let w = cross(self, 1, 0);
        let uv = fadd(self, u, v);
        let uvw = fadd(self, uv, w);
        let det = fmul(self, uvw, dz);
        let t = fmul(self, u, fz[0]);
        let t1 = fmul(self, v, fz[1]);
        let t = fadd(self, t, t1);
        let t2 = fmul(self, w, fz[2]);
        let t = fadd(self, t, t2);

        let lt = |ctx: &mut Self, a: u32| ctx.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[a, zero_f]);
        let gt =
            |ctx: &mut Self, a: u32| ctx.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[a, zero_f]);
        let (ul, vl, wl) = (lt(self, u), lt(self, v), lt(self, w));
        let back = or(self, ul, vl);
        let back = or(self, back, wl);
        let (ug, vg, wg) = (gt(self, u), gt(self, v), gt(self, w));
        let front = or(self, ug, vg);
        let front = or(self, front, wg);
        let minus = self.b.const_f32(-1.0);
        let plus = self.b.const_f32(1.0);
        let dz_down = lt(self, dz);
        let turn = self.b.select(f32_ty, dz_down, minus, plus);
        let kept = |ctx: &mut Self, from: usize, to: usize, other: usize| {
            let along = fsub(ctx, x[to], x[from]);
            let along = fmul(ctx, along, turn);
            let up = fsub(ctx, y[to], y[from]);
            let ox = fsub(ctx, x[other], x[from]);
            let ox = fmul(ctx, ox, turn);
            let ox = fmul(ctx, ox, up);
            let oy = fsub(ctx, y[other], y[from]);
            let oy = fmul(ctx, oy, along);
            let away = fsub(ctx, ox, oy);
            let below = lt(ctx, away);
            let neg_up = ctx.b.emit_res(OP_F_NEGATE, f32_ty, &[up]);
            let neg_along = ctx.b.emit_res(OP_F_NEGATE, f32_ty, &[along]);
            let out = ctx.b.select(f32_ty, below, up, neg_up);
            let rise = ctx.b.select(f32_ty, below, neg_along, along);
            let out_below = lt(ctx, out);
            let out_zero = ctx.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[out, zero_f]);
            let rising = gt(ctx, rise);
            let flat = and(ctx, out_zero, rising);
            or(ctx, out_below, flat)
        };
        let nonzero =
            |ctx: &mut Self, a: u32| ctx.b.emit_res(OP_F_UNORD_NOT_EQUAL, bool_ty, &[a, zero_f]);
        let both = and(self, back, front);
        let mut inside = not(self, both);
        for (value, (a, b, c)) in [(u, (1, 2, 0)), (v, (2, 0, 1)), (w, (0, 1, 2))] {
            let off_edge = nonzero(self, value);
            let edge = kept(self, a, b, c);
            let ok = or(self, off_edge, edge);
            inside = and(self, inside, ok);
        }
        let det_nonzero = nonzero(self, det);
        let td = fmul(self, t, det);
        let ahead = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[td, zero_f]);
        let hit = and(self, inside, det_nonzero);
        let hit = and(self, hit, ahead);
        let not_ahead = not(self, ahead);
        let not_inside = not(self, inside);
        let inside_det = and(self, inside, det_nonzero);
        let miss_t_neg = and(self, inside_det, not_ahead);

        let det_bits = self.ray_settled(det);
        let sign = self.b.const_u32(0x8000_0000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[det_bits, sign]);
        let inf = self.b.const_u32(0x7F80_0000);
        let missed = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, inf]);
        let t_bits = self.ray_settled(t);
        let distance = self.b.select(u32_ty, hit, t_bits, missed);

        let scaled = [fmul(self, u, dz), fmul(self, v, dz), fmul(self, w, dz)];
        let three = self.b.const_u32(3);
        let weight = |ctx: &mut Self, which: u32| {
            let which = ctx.b.emit_res(OP_BITWISE_AND, u32_ty, &[which, three]);
            let mut value = scaled[0];
            for (k, &s) in scaled.iter().enumerate().skip(1) {
                let k = ctx.b.const_u32(k as u32);
                let is = ctx.b.emit_res(OP_I_EQUAL, bool_ty, &[which, k]);
                value = ctx.b.select(f32_ty, is, s, value);
            }
            ctx.ray_settled(value)
        };
        let first = weight(self, id);
        let two = self.b.const_u32(2);
        let next = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[id, two]);
        let second = weight(self, next);

        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(0x3F80_0000);
        let words = [
            self.b.select(u32_ty, unusable, inf, distance),
            self.b.select(u32_ty, unusable, one, det_bits),
            self.b.select(u32_ty, unusable, zero, first),
            self.b.select(u32_ty, unusable, zero, second),
        ];
        let hit_vec = self.b.composite_construct(uvec4_ty, &words);
        (hit_vec, miss_t_neg, not_inside)
    }
}

struct Ray {
    tmax: u32,
    origin: [u32; 3],
    dir: [u32; 3],
    inv: [u32; 3],
}
