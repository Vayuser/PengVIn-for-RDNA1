
use super::lower::LoweringCtx;
use super::ops::*;

const MISS: u32 = u32::MAX;
const BOX16: u32 = 4;
const BOX32: u32 = 5;
const CORNERS: [[usize; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];

impl LoweringCtx<'_> {
    pub(crate) fn lowered_intersect(
        &mut self,
        desc: [u32; 4],
        node: u32,
        tmax: u32,
        origin: u32,
        dir: u32,
        inv_dir: u32,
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
        if self.harness.is_some() {
            return self.lowered_node(args);
        }
        let function = match self.ray_nodes_fn {
            Some(function) => function,
            None => {
                self.invalidate_cache();
                let params = [u64_ty, u32_ty, f32_ty, vec3_ty, vec3_ty, vec3_ty];
                let (interrupted, params) =
                    self.b
                        .begin_helper_function(uvec4_ty, &params, FUNC_CONTROL_NONE);
                let found = self.lowered_node(params.try_into().expect("six parameters"));
                self.b.ret_val(found);
                let function = self.b.end_helper_function(interrupted);
                self.b.name(function, "ray_nodes_intersect");
                self.invalidate_cache();
                self.ray_nodes_fn = Some(function);
                function
            }
        };
        self.b.func_call(uvec4_ty, function, &args)
    }

    fn lowered_node(&mut self, [at, kind, tmax, origin, dir, inv_dir]: [u32; 6]) -> u32 {
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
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

        let four = self.b.const_u32(BOX16);
        let is_triangle = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[kind, four]);
        let triangle_lbl = self.b.alloc_id();
        let other_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(is_triangle, triangle_lbl, other_lbl);

        self.b.label(triangle_lbl);
        let hit = self.lowered_triangle(at, kind, &ray);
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
        self.b.store(result, children);
        self.b.branch(box_merge);

        self.b.label(box_merge);
        self.b.branch(merge_lbl);

        self.b.label(merge_lbl);
        self.invalidate_cache();
        self.b.load(uvec4_ty, result)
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

    fn lowered_triangle(&mut self, at: u32, kind: u32, ray: &Ray) -> u32 {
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
        self.b.composite_construct(uvec4_ty, &words)
    }
}

struct Ray {
    tmax: u32,
    origin: [u32; 3],
    dir: [u32; 3],
    inv: [u32; 3],
}
