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
                        .begin_helper_function("ray node", uvec4_ty, &params, FUNC_CONTROL_NONE);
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
        let f32_ty = self.b.ty_f32();
        let mut any_nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[ray.tmax]);
        for c in 0..3 {
            let o = self.b.composite_extract(f32_ty, ray.origin, c);
            let d = self.b.composite_extract(f32_ty, ray.dir, c);
            let no = self.b.emit_res(OP_IS_NAN, bool_ty, &[o]);
            let nd = self.b.emit_res(OP_IS_NAN, bool_ty, &[d]);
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
        let ray = Ray {
            tmax,
            origin,
            dir,
            inv: inv_dir,
        };

        let miss = self.b.const_u32(MISS);
        let missed = self.b.const_composite(uvec4_ty, &[miss, miss, miss, miss]);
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
        let tri_end = self.b.current_label();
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
        let box_end = self.b.current_label();
        self.b.branch(box_merge);

        self.b.label(box_merge);
        let box_res = self.b.phi(uvec4_ty, &[(children, box_end), (missed, other_lbl)]);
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
        let found = self.b.phi(uvec4_ty, &[(hit, tri_end), (box_res, box_merge)]);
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

    /// Loads `count` contiguous dwords starting at `at + 4 * first_word`.
    /// BVH node addresses from [`Self::node_address`] are 64-byte aligned, so a 16-word or
    /// 12-word node slice checks the arena bound once and loads in `uvec4` chunks.
    fn node_words(&mut self, at: u32, first_word: u64, count: usize) -> Vec<u32> {
        if self.harness.is_some() || count < 4 {
            return (0..count)
                .map(|k| self.node_word(at, first_word + k as u64))
                .collect();
        }
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let start = if first_word == 0 {
            at
        } else {
            let offset = self.b.const_u64(4 * first_word);
            self.b.emit_res(OP_I_ADD, u64_ty, &[at, offset])
        };
        let base = self.title_va(start, 4 * count as u64);
        let mut out = Vec::with_capacity(count);
        for (k, n) in Self::word_chunks(count) {
            let align = if n == 4 && first_word.is_multiple_of(4) {
                16
            } else {
                4
            };
            let (ptr, ty) = self.words_ptr(base, k, n, 4);
            let value = self.b.load_aligned(ty, ptr, align);
            for j in 0..n {
                let word = if n == 1 {
                    value
                } else {
                    self.b.composite_extract(u32_ty, value, j as u32)
                };
                out.push(word);
            }
        }
        out
    }

    fn node_uvec4s(&mut self, at: u32, first_word: u64, quads: usize) -> Vec<u32> {
        let uvec4_ty = self.b.ty_uvec4();
        if self.harness.is_some() {
            return (0..quads)
                .map(|q| {
                    let w = [
                        self.node_word(at, first_word + 4 * q as u64),
                        self.node_word(at, first_word + 4 * q as u64 + 1),
                        self.node_word(at, first_word + 4 * q as u64 + 2),
                        self.node_word(at, first_word + 4 * q as u64 + 3),
                    ];
                    self.b.composite_construct(uvec4_ty, &w)
                })
                .collect();
        }
        let u64_ty = self.b.ty_u64();
        let start = if first_word == 0 {
            at
        } else {
            let offset = self.b.const_u64(4 * first_word);
            self.b.emit_res(OP_I_ADD, u64_ty, &[at, offset])
        };
        let base = self.title_va(start, 16 * quads as u64);
        (0..quads)
            .map(|q| {
                let (ptr, ty) = self.words_ptr(base, 4 * q, 4, 4);
                self.b.load_aligned(ty, ptr, 16)
            })
            .collect()
    }

    fn lowered_box(&mut self, at: u32, wide: u32, ray: &Ray) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let vec2_ty = self.b.ty_vec2_f32();
        let vec3_ty = self.b.ty_vec3_f32();
        let bool_ty = self.b.ty_bool();
        let bvec3_ty = self.b.ty_vec(bool_ty, 3);
        let uvec4_ty = self.b.ty_uvec4();

        // Load the 16-dword header (4 aligned uvec4 loads) and conditionally the 12-dword
        // BOX32 tail (3 aligned uvec4 loads) purely in SSA, avoiding a 112-byte local array.
        let low_quads = self.node_uvec4s(at, 0, 4);
        let null_q = self.b.const_null(uvec4_ty);
        let before_wide = self.b.current_label();
        let wide_lbl = self.b.alloc_id();
        let wide_merge = self.b.alloc_id();
        self.b.selection_merge(wide_merge);
        self.b.branch_cond(wide, wide_lbl, wide_merge);

        self.b.label(wide_lbl);
        let hi_loaded = self.node_uvec4s(at, 16, 3);
        let wide_end = self.b.current_label();
        self.b.branch(wide_merge);

        self.b.label(wide_merge);
        self.invalidate_cache();
        let hi_quads: [u32; 3] = std::array::from_fn(|k| {
            self.b
                .phi(uvec4_ty, &[(hi_loaded[k], wide_end), (null_q, before_wide)])
        });
        let children_vec = low_quads[0];
        let mut w = [0u32; 28];
        for (q, &quad) in low_quads.iter().chain(&hi_quads).enumerate() {
            if q == 0 {
                continue;
            }
            for j in 0..4 {
                w[4 * q + j] = self.b.composite_extract(u32_ty, quad, j as u32);
            }
        }
        // Transpose child words into 4-wide vectors so child `i` extracts in O(1) without stack slots.
        let half_cols: [u32; 3] = std::array::from_fn(|h| {
            let elems = [w[4 + h], w[7 + h], w[10 + h], w[13 + h]];
            self.b.composite_construct(uvec4_ty, &elems)
        });
        let wide_cols: [u32; 6] = std::array::from_fn(|k| {
            let elems = [w[4 + k], w[10 + k], w[16 + k], w[22 + k]];
            self.b.composite_construct(uvec4_ty, &elems)
        });

        let miss = self.b.const_u32(MISS);
        let zero_f = self.b.const_f32(0.0);
        let inf = self.b.const_f32_bits(0x7F80_0000);
        let backs = self.ray_sign_negative_v3(ray.inv);
        let neg_origin = self.b.emit_res(OP_F_NEGATE, vec3_ty, &[ray.origin]);
        let origin_inf = self.b.emit_res(OP_IS_INF, bvec3_ty, &[neg_origin]);
        let inv_exp0 = self.ray_exponent_zero_v3(ray.inv);
        let inv_inf = self.b.emit_res(OP_IS_INF, bvec3_ty, &[ray.inv]);

        let zero = self.b.const_u32(0);
        let one = self.b.const_u32(1);
        let four = self.b.const_u32(4);
        let entry = self.b.current_label();
        let header = self.b.alloc_id();
        let body = self.b.alloc_id();
        let next = self.b.alloc_id();
        let done = self.b.alloc_id();
        self.b.branch(header);

        self.b.label(header);
        let i = self.b.alloc_id();
        let i_next = self.b.alloc_id();
        self.b.emit(OP_PHI, &[u32_ty, i, zero, entry, i_next, next]);
        let near_phi: [u32; 4] = std::array::from_fn(|_| self.b.alloc_id());
        let near_next: [u32; 4] = std::array::from_fn(|_| self.b.alloc_id());
        let found_phi: [u32; 4] = std::array::from_fn(|_| self.b.alloc_id());
        let found_next: [u32; 4] = std::array::from_fn(|_| self.b.alloc_id());
        for k in 0..4 {
            self.b
                .emit(OP_PHI, &[f32_ty, near_phi[k], inf, entry, near_next[k], next]);
            self.b
                .emit(OP_PHI, &[u32_ty, found_phi[k], miss, entry, found_next[k], next]);
        }
        let more = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[i, four]);
        self.b.loop_merge(done, next);
        self.b.branch_cond(more, body, done);

        self.b.label(body);
        let child = self
            .b
            .emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[children_vec, i]);
        let half_pairs: [u32; 3] = std::array::from_fn(|h| {
            let hw = self
                .b
                .emit_res(OP_VECTOR_EXTRACT_DYNAMIC, u32_ty, &[half_cols[h], i]);
            self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[hw])
        });
        let corner = |ctx: &mut Self, high: usize, c: usize| -> u32 {
            let wide_word = ctx.b.emit_res(
                OP_VECTOR_EXTRACT_DYNAMIC,
                u32_ty,
                &[wide_cols[3 * high + c], i],
            );
            let wide_value = ctx.b.bitcast(f32_ty, wide_word);
            let half_at = 6 * high + 2 * c;
            let half_value = ctx.b.composite_extract(
                f32_ty,
                half_pairs[half_at / 4],
                ((half_at % 4) / 2) as u32,
            );
            ctx.b.select(f32_ty, wide, wide_value, half_value)
        };
        let low_c = [corner(self, 0, 0), corner(self, 0, 1), corner(self, 0, 2)];
        let high_c = [corner(self, 1, 0), corner(self, 1, 1), corner(self, 1, 2)];
        let low = self.b.composite_construct(vec3_ty, &low_c);
        let high = self.b.composite_construct(vec3_ty, &high_c);

        let front_plane = self.b.select(vec3_ty, backs, high, low);
        let back_plane = self.b.select(vec3_ty, backs, low, high);
        let from_v = self.ray_slab_v3(front_plane, neg_origin, origin_inf, ray.inv, inv_exp0, inv_inf);
        let to_v = self.ray_slab_v3(back_plane, neg_origin, origin_inf, ray.inv, inv_exp0, inv_inf);
        let fx = self.b.composite_extract(f32_ty, from_v, 0);
        let fy = self.b.composite_extract(f32_ty, from_v, 1);
        let fz = self.b.composite_extract(f32_ty, from_v, 2);
        let tx = self.b.composite_extract(f32_ty, to_v, 0);
        let ty = self.b.composite_extract(f32_ty, to_v, 1);
        let tz = self.b.composite_extract(f32_ty, to_v, 2);
        let enter_xy = self.b.glsl(f32_ty, GLSL_N_MAX, &[fx, fy]);
        let enter = self.b.glsl(f32_ty, GLSL_N_MAX, &[enter_xy, fz]);
        let leave_xy = self.b.glsl(f32_ty, GLSL_N_MIN, &[tx, ty]);
        let leave = self.b.glsl(f32_ty, GLSL_N_MIN, &[leave_xy, tz]);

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
        self.b.branch(next);

        self.b.label(next);
        for k in 0..4 {
            let kc = self.b.const_u32(k as u32);
            let is_k = self.b.emit_res(OP_I_EQUAL, bool_ty, &[i, kc]);
            self.b
                .emit(OP_SELECT, &[f32_ty, near_next[k], is_k, near, near_phi[k]]);
            self.b
                .emit(OP_SELECT, &[u32_ty, found_next[k], is_k, found, found_phi[k]]);
        }
        self.b.emit(OP_I_ADD, &[u32_ty, i_next, i, one]);
        self.b.branch(header);

        self.b.label(done);
        let mut near = near_phi;
        let mut found = found_phi;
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

    fn splat_f32_v3(&mut self, c: u32) -> u32 {
        let vec3_ty = self.b.ty_vec3_f32();
        self.b.const_composite(vec3_ty, &[c, c, c])
    }

    fn splat_u32_v3(&mut self, c: u32) -> u32 {
        let uvec3_ty = self.b.ty_uvec3();
        self.b.const_composite(uvec3_ty, &[c, c, c])
    }

    fn ray_slab_v3(
        &mut self,
        plane: u32,
        neg_origin: u32,
        origin_inf: u32,
        inv: u32,
        inv_exp0: u32,
        inv_inf: u32,
    ) -> u32 {
        let vec3_ty = self.b.ty_vec3_f32();
        let bool_ty = self.b.ty_bool();
        let bvec3_ty = self.b.ty_vec(bool_ty, 3);
        let sum = self.b.emit_res(OP_F_ADD, vec3_ty, &[plane, neg_origin]);
        let part = self.b.emit_res(OP_F_SUB, vec3_ty, &[sum, plane]);
        let kept = self.b.emit_res(OP_F_SUB, vec3_ty, &[sum, part]);
        let lost_a = self.b.emit_res(OP_F_SUB, vec3_ty, &[plane, kept]);
        let lost_b = self.b.emit_res(OP_F_SUB, vec3_ty, &[neg_origin, part]);
        let lost = self.b.emit_res(OP_F_ADD, vec3_ty, &[lost_a, lost_b]);
        let plane_inf = self.b.emit_res(OP_IS_INF, bvec3_ty, &[plane]);
        let any_inf_add = self
            .b
            .emit_res(OP_LOGICAL_OR, bvec3_ty, &[plane_inf, origin_inf]);
        let from = self.ray_toward_zero_v3(sum, lost, any_inf_add);

        let product = self.b.emit_res(OP_F_MUL, vec3_ty, &[from, inv]);
        let a = self.ray_exponent_zero_v3(from);
        let scaled = self.b.emit_res(OP_F_MUL, vec3_ty, &[a, inv_exp0]);
        let unscaled = self.b.emit_res(OP_F_NEGATE, vec3_ty, &[scaled]);
        let lost = self.b.glsl(vec3_ty, GLSL_FMA, &[a, inv_exp0, unscaled]);
        let from_inf = self.b.emit_res(OP_IS_INF, bvec3_ty, &[from]);
        let any_inf_mul = self
            .b
            .emit_res(OP_LOGICAL_OR, bvec3_ty, &[from_inf, inv_inf]);
        self.ray_toward_zero_v3(product, lost, any_inf_mul)
    }

    fn ray_exponent_zero_v3(&mut self, x: u32) -> u32 {
        let uvec3_ty = self.b.ty_uvec3();
        let vec3_ty = self.b.ty_vec3_f32();
        let bool_ty = self.b.ty_bool();
        let bvec3_ty = self.b.ty_vec(bool_ty, 3);
        let size = self.b.glsl(vec3_ty, GLSL_F_ABS, &[x]);
        let smallest_s = self.b.const_f32(f32::MIN_POSITIVE);
        let smallest = self.splat_f32_v3(smallest_s);
        let tiny = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN, bvec3_ty, &[size, smallest]);
        let up_s = self.b.const_f32(2f32.powi(64));
        let up = self.splat_f32_v3(up_s);
        let raised = self.b.emit_res(OP_F_MUL, vec3_ty, &[x, up]);
        let x = self.b.select(vec3_ty, tiny, raised, x);
        let bits = self.b.bitcast(uvec3_ty, x);
        let keep_s = self.b.const_u32(0x807F_FFFF);
        let keep = self.splat_u32_v3(keep_s);
        let bits = self.b.emit_res(OP_BITWISE_AND, uvec3_ty, &[bits, keep]);
        let one_s = self.b.const_u32(0x3F80_0000);
        let one = self.splat_u32_v3(one_s);
        let bits = self.b.emit_res(OP_BITWISE_OR, uvec3_ty, &[bits, one]);
        self.b.bitcast(vec3_ty, bits)
    }

    fn ray_toward_zero_v3(&mut self, rounded: u32, lost: u32, any_inf: u32) -> u32 {
        let uvec3_ty = self.b.ty_uvec3();
        let vec3_ty = self.b.ty_vec3_f32();
        let bool_ty = self.b.ty_bool();
        let bvec3_ty = self.b.ty_vec(bool_ty, 3);
        let zero_s = self.b.const_f32(0.0);
        let zero = self.splat_f32_v3(zero_s);
        let lost_up = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN, bvec3_ty, &[lost, zero]);
        let lost_down = self.b.emit_res(OP_F_ORD_LESS_THAN, bvec3_ty, &[lost, zero]);
        let up = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN, bvec3_ty, &[rounded, zero]);
        let down = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN, bvec3_ty, &[rounded, zero]);
        let away_up = self.b.emit_res(OP_LOGICAL_AND, bvec3_ty, &[up, lost_down]);
        let away_down = self.b.emit_res(OP_LOGICAL_AND, bvec3_ty, &[down, lost_up]);
        let away = self
            .b
            .emit_res(OP_LOGICAL_OR, bvec3_ty, &[away_up, away_down]);
        let huge = self.b.emit_res(OP_IS_INF, bvec3_ty, &[rounded]);
        let bounded = self.b.emit_res(OP_LOGICAL_NOT, bvec3_ty, &[huge]);
        let away = self.b.emit_res(OP_LOGICAL_AND, bvec3_ty, &[away, bounded]);
        let bits = self.b.bitcast(uvec3_ty, rounded);
        let one_s = self.b.const_u32(1);
        let one = self.splat_u32_v3(one_s);
        let closer = self.b.emit_res(OP_I_SUB, uvec3_ty, &[bits, one]);
        let bits = self.b.select(uvec3_ty, away, closer, bits);

        let finite = self.b.emit_res(OP_LOGICAL_NOT, bvec3_ty, &[any_inf]);
        let overflow = self.b.emit_res(OP_LOGICAL_AND, bvec3_ty, &[huge, finite]);
        let sign_s = self.b.const_u32(0x8000_0000);
        let sign = self.splat_u32_v3(sign_s);
        let sign = self.b.emit_res(OP_BITWISE_AND, uvec3_ty, &[bits, sign]);
        let largest_s = self.b.const_u32(0x7F7F_FFFF);
        let largest = self.splat_u32_v3(largest_s);
        let largest = self.b.emit_res(OP_BITWISE_OR, uvec3_ty, &[sign, largest]);
        let bits = self.b.select(uvec3_ty, overflow, largest, bits);
        self.b.bitcast(vec3_ty, bits)
    }

    fn ray_sign_negative_v3(&mut self, x: u32) -> u32 {
        let uvec3_ty = self.b.ty_uvec3();
        let bool_ty = self.b.ty_bool();
        let bvec3_ty = self.b.ty_vec(bool_ty, 3);
        let bits = self.b.bitcast(uvec3_ty, x);
        let sign_s = self.b.const_u32(0x8000_0000);
        let sign = self.splat_u32_v3(sign_s);
        let sign = self.b.emit_res(OP_BITWISE_AND, uvec3_ty, &[bits, sign]);
        let zero_s = self.b.const_u32(0);
        let zero = self.splat_u32_v3(zero_s);
        self.b.emit_res(OP_I_NOT_EQUAL, bvec3_ty, &[sign, zero])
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
        let vec3_ty = self.b.ty_vec3_f32();
        let bool_ty = self.b.ty_bool();
        let bvec3_ty = self.b.ty_vec(bool_ty, 3);
        let uvec4_ty = self.b.ty_uvec4();

        let uvec3_ty = self.b.ty_uvec3();
        let raw = self.node_words(at, 0, 16);
        let vertices: [u32; 5] = std::array::from_fn(|v| {
            let u = self
                .b
                .composite_construct(uvec3_ty, &[raw[3 * v], raw[3 * v + 1], raw[3 * v + 2]]);
            self.b.bitcast(vec3_ty, u)
        });
        let ids = raw[15];
        let kinds: [u32; 4] = std::array::from_fn(|k| {
            let k = self.b.const_u32(k as u32);
            self.b.emit_res(OP_I_EQUAL, bool_ty, &[kind, k])
        });
        let corners: [u32; 3] = std::array::from_fn(|j| {
            let mut v = vertices[CORNERS[3][j]];
            for k in (0..3).rev() {
                v = self.b.select(vec3_ty, kinds[k], vertices[CORNERS[k][j]], v);
            }
            v
        });
        let eight = self.b.const_u32(8);
        let shift = self.b.emit_res(OP_I_MUL, u32_ty, &[kind, eight]);
        let id = self
            .b
            .emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[ids, shift]);

        let fmul = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_F_MUL, f32_ty, &[a, b]);
        let fadd = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_F_ADD, f32_ty, &[a, b]);
        let and = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_LOGICAL_AND, bool_ty, &[a, b]);
        let or = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_LOGICAL_OR, bool_ty, &[a, b]);
        let not = |ctx: &mut Self, a: u32| ctx.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[a]);
        let zero_f = self.b.const_f32(0.0);
        let zero_v3 = self.splat_f32_v3(zero_f);

        let orig_nan = self.b.emit_res(OP_IS_NAN, bvec3_ty, &[ray.origin]);
        let orig_inf = self.b.emit_res(OP_IS_INF, bvec3_ty, &[ray.origin]);
        let dir_nan = self.b.emit_res(OP_IS_NAN, bvec3_ty, &[ray.dir]);
        let inv_nan = self.b.emit_res(OP_IS_NAN, bvec3_ty, &[ray.inv]);
        let bad_v = self.b.emit_res(OP_LOGICAL_OR, bvec3_ty, &[orig_nan, orig_inf]);
        let bad_v = self.b.emit_res(OP_LOGICAL_OR, bvec3_ty, &[bad_v, dir_nan]);
        let bad_v = self.b.emit_res(OP_LOGICAL_OR, bvec3_ty, &[bad_v, inv_nan]);
        let bad_x = self.b.composite_extract(bool_ty, bad_v, 0);
        let bad_y = self.b.composite_extract(bool_ty, bad_v, 1);
        let bad_z = self.b.composite_extract(bool_ty, bad_v, 2);
        let tmax_nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[ray.tmax]);
        let unusable = or(self, tmax_nan, bad_x);
        let unusable = or(self, unusable, bad_y);
        let unusable = or(self, unusable, bad_z);

        let split = |ctx: &mut Self, v: u32| -> [u32; 3] {
            std::array::from_fn(|c| ctx.b.composite_extract(f32_ty, v, c as u32))
        };
        let d = split(self, ray.dir);
        let wide_v = self.b.glsl(vec3_ty, GLSL_F_ABS, &[ray.dir]);
        let wide = split(self, wide_v);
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

        let from_v: [u32; 3] =
            std::array::from_fn(|k| self.b.emit_res(OP_F_SUB, vec3_ty, &[corners[k], ray.origin]));
        let from: [[u32; 3]; 3] = std::array::from_fn(|k| split(self, from_v[k]));
        let dz = pick(self, d, 0);
        let dx = pick(self, d, 1);
        let dy = pick(self, d, 2);
        let fz: [u32; 3] = std::array::from_fn(|k| pick(self, from[k], 0));
        let fx: [u32; 3] = std::array::from_fn(|k| pick(self, from[k], 1));
        let fy: [u32; 3] = std::array::from_fn(|k| pick(self, from[k], 2));
        let fz_v = self.b.composite_construct(vec3_ty, &fz);
        let fx_v = self.b.composite_construct(vec3_ty, &fx);
        let fy_v = self.b.composite_construct(vec3_ty, &fy);
        let dz_v = self.b.composite_construct(vec3_ty, &[dz, dz, dz]);
        let dx_v = self.b.composite_construct(vec3_ty, &[dx, dx, dx]);
        let dy_v = self.b.composite_construct(vec3_ty, &[dy, dy, dy]);
        let x_a = self.b.emit_res(OP_F_MUL, vec3_ty, &[fx_v, dz_v]);
        let x_b = self.b.emit_res(OP_F_MUL, vec3_ty, &[dx_v, fz_v]);
        let x_v = self.b.emit_res(OP_F_SUB, vec3_ty, &[x_a, x_b]);
        let y_a = self.b.emit_res(OP_F_MUL, vec3_ty, &[fy_v, dz_v]);
        let y_b = self.b.emit_res(OP_F_MUL, vec3_ty, &[dy_v, fz_v]);
        let y_v = self.b.emit_res(OP_F_SUB, vec3_ty, &[y_a, y_b]);
        let x = split(self, x_v);
        let y = split(self, y_v);
        // Lanes 0, 1, 2 compute u = cross(2, 1), v = cross(0, 2), w = cross(1, 0) in parallel.
        let x_to = self.b.composite_construct(vec3_ty, &[x[2], x[0], x[1]]);
        let x_from = self.b.composite_construct(vec3_ty, &[x[1], x[2], x[0]]);
        let y_to = self.b.composite_construct(vec3_ty, &[y[2], y[0], y[1]]);
        let y_from = self.b.composite_construct(vec3_ty, &[y[1], y[2], y[0]]);
        let c_a = self.b.emit_res(OP_F_MUL, vec3_ty, &[x_to, y_from]);
        let c_b = self.b.emit_res(OP_F_MUL, vec3_ty, &[y_to, x_from]);
        let uvw_v = self.b.emit_res(OP_F_SUB, vec3_ty, &[c_a, c_b]);
        let [u, v, w] = split(self, uvw_v);
        let uv = fadd(self, u, v);
        let uvw = fadd(self, uv, w);
        let det = fmul(self, uvw, dz);
        let t_v = self.b.emit_res(OP_F_MUL, vec3_ty, &[uvw_v, fz_v]);
        let [t0, t1, t2] = split(self, t_v);
        let t = fadd(self, t0, t1);
        let t = fadd(self, t, t2);

        let any_bvec3 = |ctx: &mut Self, bv: u32| {
            let b0 = ctx.b.composite_extract(bool_ty, bv, 0);
            let b1 = ctx.b.composite_extract(bool_ty, bv, 1);
            let b2 = ctx.b.composite_extract(bool_ty, bv, 2);
            let b01 = ctx.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b0, b1]);
            ctx.b.emit_res(OP_LOGICAL_OR, bool_ty, &[b01, b2])
        };
        let back_v = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN, bvec3_ty, &[uvw_v, zero_v3]);
        let front_v = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN, bvec3_ty, &[uvw_v, zero_v3]);
        let back = any_bvec3(self, back_v);
        let front = any_bvec3(self, front_v);

        let minus = self.b.const_f32(-1.0);
        let plus = self.b.const_f32(1.0);
        let dz_down = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[dz, zero_f]);
        let turn = self.b.select(f32_ty, dz_down, minus, plus);
        let turn_v = self.b.composite_construct(vec3_ty, &[turn, turn, turn]);
        // Vectorized top-left edge tie-breaker for edges (1->2, other=0), (2->0, other=1), (0->1, other=2).
        let along = self.b.emit_res(OP_F_SUB, vec3_ty, &[x_to, x_from]);
        let along = self.b.emit_res(OP_F_MUL, vec3_ty, &[along, turn_v]);
        let up = self.b.emit_res(OP_F_SUB, vec3_ty, &[y_to, y_from]);
        let ox = self.b.emit_res(OP_F_SUB, vec3_ty, &[x_v, x_from]);
        let ox = self.b.emit_res(OP_F_MUL, vec3_ty, &[ox, turn_v]);
        let ox = self.b.emit_res(OP_F_MUL, vec3_ty, &[ox, up]);
        let oy = self.b.emit_res(OP_F_SUB, vec3_ty, &[y_v, y_from]);
        let oy = self.b.emit_res(OP_F_MUL, vec3_ty, &[oy, along]);
        let away = self.b.emit_res(OP_F_SUB, vec3_ty, &[ox, oy]);
        let below = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN, bvec3_ty, &[away, zero_v3]);
        let neg_up = self.b.emit_res(OP_F_NEGATE, vec3_ty, &[up]);
        let neg_along = self.b.emit_res(OP_F_NEGATE, vec3_ty, &[along]);
        let out = self.b.select(vec3_ty, below, up, neg_up);
        let rise = self.b.select(vec3_ty, below, neg_along, along);
        let out_below = self
            .b
            .emit_res(OP_F_ORD_LESS_THAN, bvec3_ty, &[out, zero_v3]);
        let out_zero = self.b.emit_res(OP_F_ORD_EQUAL, bvec3_ty, &[out, zero_v3]);
        let rising = self
            .b
            .emit_res(OP_F_ORD_GREATER_THAN, bvec3_ty, &[rise, zero_v3]);
        let flat = self.b.emit_res(OP_LOGICAL_AND, bvec3_ty, &[out_zero, rising]);
        let edge_v = self.b.emit_res(OP_LOGICAL_OR, bvec3_ty, &[out_below, flat]);
        let off_edge_v = self
            .b
            .emit_res(OP_F_UNORD_NOT_EQUAL, bvec3_ty, &[uvw_v, zero_v3]);
        let ok_v = self.b.emit_res(OP_LOGICAL_OR, bvec3_ty, &[off_edge_v, edge_v]);
        let ok0 = self.b.composite_extract(bool_ty, ok_v, 0);
        let ok1 = self.b.composite_extract(bool_ty, ok_v, 1);
        let ok2 = self.b.composite_extract(bool_ty, ok_v, 2);

        let both = and(self, back, front);
        let inside = not(self, both);
        let inside = and(self, inside, ok0);
        let inside = and(self, inside, ok1);
        let inside = and(self, inside, ok2);
        let det_nonzero = self
            .b
            .emit_res(OP_F_UNORD_NOT_EQUAL, bool_ty, &[det, zero_f]);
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

        let scaled_v = self.b.emit_res(OP_F_MUL, vec3_ty, &[uvw_v, dz_v]);
        let scaled = split(self, scaled_v);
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
    origin: u32,
    dir: u32,
    inv: u32,
}
