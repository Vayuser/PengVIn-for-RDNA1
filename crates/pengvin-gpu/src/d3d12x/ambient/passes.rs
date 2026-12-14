//! The passes: the radiance image to cells and their mean, the reflections bounded, a volume's
//! light bounded, the diffuse light raised to an estimate of it and bounded, a buffer copied out.
//! The reference's HLSL (`ambient.rs` of Leonida_v540), in SPIR-V.

use super::spv::*;
use super::{CELLS, CX, CY, PX, PY};
use crate::vk::retile::spv::{
    DIM_2D, DIM_3D, OP_BRANCH, OP_BRANCH_CONDITIONAL, OP_IADD, OP_IMUL, OP_ISUB, OP_LOOP_MERGE, OP_PHI,
    OP_UGREATER_THAN_EQUAL, OP_ULESS_THAN,
};

/// Where sample `s` of five along an axis falls in `size` texels, from the cell `cell` of `cells`:
/// cut to a whole number, as a cast to uint is, and never past the last texel.
fn sample(k: &mut K, cell: u32, s: u32, size: u32, cells: u32) -> u32 {
    let along = k.f((s as f32 + 0.5) / 5.0);
    let one_of = k.f(1.0 / cells as f32);
    let place = k.u_to_f(cell);
    let place = k.f_bin(OP_F_ADD, k.t_f32, place, along);
    let length = k.u_to_f(size);
    let place = k.f_bin(OP_F_MUL, k.t_f32, place, length);
    let place = k.f_bin(OP_F_MUL, k.t_f32, place, one_of);
    let place = k.b.op_res(OP_CONVERT_F_TO_U, k.t_u32, &[place]);
    let one = k.c(1);
    let last = k.i_bin(OP_ISUB, k.t_u32, size, one);
    k.glsl(k.t_u32, GLSL_UMIN, &[place, last])
}

/// Opens a block for the thread where the cells' mean was never measured (its fourth part is 0):
/// that block is the caller's to end, the id of the block after it is the answer.
fn never_measured(k: &mut K, kept: u32) -> u32 {
    let age = k.part(k.t_f32, kept, 3);
    let none = k.f(0.0);
    let never = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, none, age);
    k.block(never)
}

/// Overwrites every texel of the 2D radiance image with constant `(0.0, 2.0, 0.0, 1.0)` (Run 3 feedback probe).
pub(super) fn green() -> Vec<u32> {
    let mut k = K::new([8, 8, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let past_x = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, x, width);
    let past_y = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, y, height);
    let outside = k.either(past_x, past_y);
    let merge = k.block(outside);
    k.leave();
    k.label(merge);
    let image = k.image();
    let coord = k.construct(k.t_v2u, &[x, y]);
    let zero = k.f(0.0);
    let two = k.f(2.0);
    let one = k.f(1.0);
    let val = k.construct(k.t_v4f, &[zero, two, zero, one]);
    k.write(image, coord, val);
    k.finish()
}

/// The radiance image to the cells: each cell the mean of 25 samples of the light the visible
/// surfaces send out. Lamps and glints count, but not for everything.
pub(super) fn keep() -> Vec<u32> {
    let mut k = K::new([8, 4, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let cells = k.arg_u64(11);
    let image = k.image();
    let zero = k.f(0.0);
    let nothing = k.splat(zero);
    let mut sum = nothing;
    for step in 0..25 {
        let px = sample(&mut k, x, step % 5, width, CX);
        let py = sample(&mut k, y, step / 5, height, CY);
        let coord = k.construct(k.t_v2u, &[px, py]);
        let texel = k.read(image, coord);
        let light = k.xyz(texel);
        // A sample that is no number or an infinity is no light.
        let wild = k.wild(light);
        let light = k.select(k.t_v3f, wild, nothing, light);
        let twenty = k.f(20.0);
        let luma = k.luma(light);
        let over = k.f_bin(OP_F_DIV, k.t_f32, luma, twenty);
        let one = k.f(1.0);
        let over = k.max(k.t_f32, over, one);
        let over = k.splat(over);
        let light = k.f_bin(OP_F_DIV, k.t_v3f, light, over);
        sum = k.f_bin(OP_F_ADD, k.t_v3f, sum, light);
    }
    let share = k.f(1.0 / 25.0);
    let share = k.splat(share);
    let mean = k.f_bin(OP_F_MUL, k.t_v3f, sum, share);
    let across = k.c(CX);
    let index = k.i_bin(OP_IMUL, k.t_u32, y, across);
    let index = k.i_bin(OP_IADD, k.t_u32, index, x);
    let at = k.offset(cells, index, 16);
    let r = k.part(k.t_f32, mean, 0);
    let g = k.part(k.t_f32, mean, 1);
    let b = k.part(k.t_f32, mean, 2);
    let one = k.f(1.0);
    let cell = k.construct(k.t_v4f, &[r, g, b, one]);
    k.store_v4f(at, cell);
    k.finish()
}

/// The cells' mean, kept at the end of the cells: a share of the way to this frame's, the whole way
/// the first time.
pub(super) fn mean() -> Vec<u32> {
    let mut k = K::new([1, 1, 1], DIM_2D);
    let cells = k.arg_u64(11);
    let follow = k.arg_f32(14);
    let zero = k.c(0);
    let one = k.c(1);
    let none = k.f(0.0);
    let nothing = k.splat(none);
    let entry = k.entry;
    let header = k.id();
    let body = k.id();
    let cont = k.id();
    let merge = k.id();
    let next = k.id();
    let grown = k.id();
    k.b.inst(OP_BRANCH, &[header]);
    k.label(header);
    let i = k.b.op_res(OP_PHI, k.t_u32, &[zero, entry, next, cont]);
    let sum = k.b.op_res(OP_PHI, k.t_v3f, &[nothing, entry, grown, cont]);
    let limit = k.c(CELLS);
    let less = k.cmp(OP_ULESS_THAN, k.t_bool, i, limit);
    k.b.inst(OP_LOOP_MERGE, &[merge, cont, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[less, body, merge]);
    k.label(body);
    let at = k.offset(cells, i, 16);
    let cell = k.load_v4f(at);
    let light = k.xyz(cell);
    k.b.inst(OP_F_ADD, &[k.t_v3f, grown, sum, light]);
    k.b.inst(OP_BRANCH, &[cont]);
    k.label(cont);
    k.b.inst(OP_IADD, &[k.t_u32, next, i, one]);
    k.b.inst(OP_BRANCH, &[header]);
    k.label(merge);
    let share = k.f(1.0 / CELLS as f32);
    let share = k.splat(share);
    let now = k.f_bin(OP_F_MUL, k.t_v3f, sum, share);
    let last = k.c(CELLS);
    let kept_at = k.offset(cells, last, 16);
    let kept = k.load_v4f(kept_at);
    let was = k.xyz(kept);
    let age = k.part(k.t_f32, kept, 3);
    let zero_f = k.f(0.0);
    let kept_before = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, age, zero_f);
    let whole = k.f(1.0);
    let way = k.select(k.t_f32, kept_before, follow, whole);
    let mixed = k.mix(was, now, way);
    let r = k.part(k.t_f32, mixed, 0);
    let g = k.part(k.t_f32, mixed, 1);
    let b = k.part(k.t_f32, mixed, 2);
    let out = k.construct(k.t_v4f, &[r, g, b, whole]);
    k.store_v4f(kept_at, out);
    k.finish()
}

/// The reflections bounded: pulled towards their own light where a colour is far from it, and never
/// brighter than the cap times the light around.
pub(super) fn guard() -> Vec<u32> {
    let mut k = K::new([8, 8, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let past_x = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, x, width);
    let past_y = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, y, height);
    let outside = k.either(past_x, past_y);
    let merge = k.block(outside);
    k.leave();
    k.label(merge);
    let image = k.image();
    let coord = k.construct(k.t_v2u, &[x, y]);
    let texel = k.read(image, coord);
    let words = k.words(texel);
    let word = k.part(k.t_u32, words, 0);
    let c = k.unpack(word);
    let light = k.luma(c);
    let peak = k.peak(c);
    let tiny = k.f(1e-6);
    let under = k.max(k.t_f32, light, tiny);
    let ratio = k.f_bin(OP_F_DIV, k.t_f32, peak, under);
    let two = k.f(2.0);
    let ratio = k.f_bin(OP_F_SUB, k.t_f32, ratio, two);
    let half = k.f(0.5);
    let pull = k.f_bin(OP_F_MUL, k.t_f32, ratio, half);
    let zero = k.f(0.0);
    let one = k.f(1.0);
    let pull = k.glsl(k.t_f32, GLSL_FCLAMP, &[pull, zero, one]);
    let grey = k.splat(light);
    let c = k.mix(c, grey, pull);
    // The light around: the room's, and at least a little.
    let cells = k.arg_u64(11);
    let last = k.c(CELLS);
    let room_at = k.offset(cells, last, 16);
    let kept = k.load_v4f(room_at);
    // Until the light around was measured once, the reflection stays as the title keeps it.
    let merge = never_measured(&mut k, kept);
    k.leave();
    k.label(merge);
    let room = k.xyz(kept);
    let room = k.luma(room);
    let least = k.f(0.05);
    let room = k.max(k.t_f32, room, least);
    let cap = k.arg_f32(13);
    let cap = k.f_bin(OP_F_MUL, k.t_f32, cap, room);
    let over = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, light, cap);
    let scale_to = k.f_bin(OP_F_DIV, k.t_f32, cap, under);
    let scale = k.select(k.t_f32, over, scale_to, one);
    let by = k.splat(scale);
    let c = k.f_bin(OP_F_MUL, k.t_v3f, c, by);
    let word = k.pack(c);
    let zero = k.c(0);
    let words = k.construct(k.t_v4u, &[word, zero, zero, zero]);
    let texel = k.texel(words);
    k.write(image, coord, texel);
    k.finish()
}

/// A volume's light bounded: no more than the cap times the light around, and a cell that holds no
/// number or an infinity is no light at all.
pub(super) fn volume() -> Vec<u32> {
    let mut k = K::new([4, 4, 4], DIM_3D);
    let x = k.gid(0);
    let y = k.gid(1);
    let z = k.gid(2);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let depth = k.arg_u32(10);
    let past_x = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, x, width);
    let past_y = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, y, height);
    let past_z = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, z, depth);
    let past_xy = k.either(past_x, past_y);
    let outside = k.either(past_xy, past_z);
    let merge = k.block(outside);
    k.leave();
    k.label(merge);
    let image = k.image();
    let coord = k.construct(k.t_v3u, &[x, y, z]);
    let texel = k.read(image, coord);
    let light = k.xyz(texel);
    // A cell that holds no number or an infinity is no light.
    let wild = k.wild(light);
    let merge = k.block(wild);
    let zero = k.f(0.0);
    let black = k.splat4(zero);
    k.write(image, coord, black);
    k.leave();
    k.label(merge);
    let cells = k.arg_u64(11);
    let last = k.c(CELLS);
    let room_at = k.offset(cells, last, 16);
    let kept = k.load_v4f(room_at);
    // Until the light around was measured once, the light stays as the title keeps it.
    let merge = never_measured(&mut k, kept);
    k.leave();
    k.label(merge);
    let room = k.xyz(kept);
    let room = k.luma(room);
    let room = k.max(k.t_f32, room, zero);
    let cap = k.arg_f32(13);
    let cap = k.f_bin(OP_F_MUL, k.t_f32, cap, room);
    let abs_max = k.f(20.0);
    let cap = k.min(k.t_f32, cap, abs_max);
    let has = k.luma(light);
    let over = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, has, cap);
    let merge = k.block(over);
    let scale = k.f_bin(OP_F_DIV, k.t_f32, cap, has);
    let by = k.splat4(scale);
    let scaled = k.f_bin(OP_F_MUL, k.t_v4f, texel, by);
    k.write(image, coord, scaled);
    k.close(merge);
    k.finish()
}

/// The buffer copied out as it is: three floats a texel of floats, a word a texel of packed words.
pub(super) fn grab(volume: bool, packed: bool) -> Vec<u32> {
    let dim = if volume { DIM_3D } else { DIM_2D };
    let local = if volume { [4, 4, 4] } else { [8, 8, 1] };
    let mut k = K::new(local, dim);
    let x = k.gid(0);
    let y = k.gid(1);
    let zero = k.c(0);
    let one = k.c(1);
    let z = if volume { k.gid(2) } else { zero };
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let depth = if volume { k.arg_u32(10) } else { one };
    let past_x = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, x, width);
    let past_y = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, y, height);
    let past_z = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, z, depth);
    let past_xy = k.either(past_x, past_y);
    let outside = k.either(past_xy, past_z);
    let merge = k.block(outside);
    k.leave();
    k.label(merge);
    let image = k.image();
    let coord = if volume { k.construct(k.t_v3u, &[x, y, z]) } else { k.construct(k.t_v2u, &[x, y]) };
    let texel = k.read(image, coord);
    let rows = k.i_bin(OP_IMUL, k.t_u32, z, height);
    let rows = k.i_bin(OP_IADD, k.t_u32, rows, y);
    let index = k.i_bin(OP_IMUL, k.t_u32, rows, width);
    let index = k.i_bin(OP_IADD, k.t_u32, index, x);
    let out = k.arg_u64(12);
    if packed {
        let at = k.offset(out, index, 4);
        let words = k.words(texel);
        let word = k.part(k.t_u32, words, 0);
        k.store_u32(at, word);
    } else {
        let at = k.offset(out, index, 12);
        let r = k.part(k.t_f32, texel, 0);
        let g = k.part(k.t_f32, texel, 1);
        let b = k.part(k.t_f32, texel, 2);
        k.store_f32(at, r);
        let four = k.u64c(4);
        let at_g = k.add64(at, four);
        k.store_f32(at_g, g);
        let eight = k.u64c(8);
        let at_b = k.add64(at, eight);
        k.store_f32(at_b, b);
    }
    k.finish()
}

/// The texel a thread of a grid of `across` stands for along a side of `size` texels: cut to a whole
/// number, as a cast to uint is.
fn texel_of(k: &mut K, at: u32, size: u32, across: u32, half: u32) -> u32 {
    let place = k.u_to_f(at);
    let place = k.f_bin(OP_F_ADD, k.t_f32, place, half);
    let size = k.u_to_f(size);
    let place = k.f_bin(OP_F_MUL, k.t_f32, place, size);
    let across = k.u_to_f(across);
    let place = k.f_bin(OP_F_DIV, k.t_f32, place, across);
    k.b.op_res(OP_CONVERT_F_TO_U, k.t_u32, &[place])
}

/// The point a thread sees at the texel it stands for (a grid of `across` x `down` over an image of
/// `width` x `height`), in metres from the eye (x right, y up, z away): the reference's `seen`, the
/// eye 0.1 m near and 0.45 the half of the view's height a metre away. As in the reference's default,
/// where its view of the depth is the stencil plane and nothing of the depth is read, every point is
/// the farthest away it takes: 1,000 m. So no shade in creases, and every cell weighs alike.
fn seen(k: &mut K, x: u32, y: u32, width: u32, height: u32, across: u32, down: u32) -> u32 {
    let half = k.f(0.5);
    let across = k.c(across);
    let down = k.c(down);
    let px = texel_of(k, x, width, across, half);
    let py = texel_of(k, y, height, down, half);
    let wf = k.u_to_f(width);
    let hf = k.u_to_f(height);
    let two = k.f(2.0);
    let one = k.f(1.0);
    let fx = k.u_to_f(px);
    let fx = k.f_bin(OP_F_ADD, k.t_f32, fx, half);
    let fx = k.f_bin(OP_F_DIV, k.t_f32, fx, wf);
    let fx = k.f_bin(OP_F_MUL, k.t_f32, fx, two);
    let nx = k.f_bin(OP_F_SUB, k.t_f32, fx, one);
    let fy = k.u_to_f(py);
    let fy = k.f_bin(OP_F_ADD, k.t_f32, fy, half);
    let fy = k.f_bin(OP_F_DIV, k.t_f32, fy, hf);
    let fy = k.f_bin(OP_F_MUL, k.t_f32, fy, two);
    let ny = k.f_bin(OP_F_SUB, k.t_f32, fy, one);
    let tan_y = k.f(0.45);
    let far = k.f(1000.0);
    // ndc.x * tan_y * size.x / size.y * z
    let right = k.f_bin(OP_F_MUL, k.t_f32, nx, tan_y);
    let right = k.f_bin(OP_F_MUL, k.t_f32, right, wf);
    let right = k.f_bin(OP_F_DIV, k.t_f32, right, hf);
    let right = k.f_bin(OP_F_MUL, k.t_f32, right, far);
    // -ndc.y * tan_y * z
    let up = k.b.op_res(OP_F_NEGATE, k.t_f32, &[ny]);
    let up = k.f_bin(OP_F_MUL, k.t_f32, up, tan_y);
    let up = k.f_bin(OP_F_MUL, k.t_f32, up, far);
    k.construct(k.t_v3f, &[right, up, far])
}

/// Where the cells lie, for the gather: a grid of [`CX`] x [`CY`] over the light's image.
pub(super) fn place() -> Vec<u32> {
    let mut k = K::new([8, 4, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let point = seen(&mut k, x, y, width, height, CX, CY);
    let right = k.part(k.t_f32, point, 0);
    let up = k.part(k.t_f32, point, 1);
    let far = k.part(k.t_f32, point, 2);
    let reach = k.f_bin(OP_F_MUL, k.t_f32, far, far);
    let value = k.construct(k.t_v4f, &[right, up, far, reach]);
    let cells = k.arg_u64(11);
    let across = k.c(CX);
    let row = k.i_bin(OP_IMUL, k.t_u32, y, across);
    let index = k.i_bin(OP_IADD, k.t_u32, row, x);
    let after = k.c(CELLS + 1);
    let index = k.i_bin(OP_IADD, k.t_u32, index, after);
    let at = k.offset(cells, index, 16);
    k.store_v4f(at, value);
    k.finish()
}

/// The estimate of the diffuse light at [`PX`] x [`PY`] points: for every point, the cells' light
/// weighed by the share of the point's surroundings each covers, as a mean and a direction (first-order
/// harmonics). Three float4s a point: red, green and blue, each its direction (x, y, z) and its mean
/// (w).
pub(super) fn gather() -> Vec<u32> {
    let mut k = K::new([8, 2, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let point = seen(&mut k, x, y, width, height, PX, PY);
    let far = k.part(k.t_f32, point, 2);
    let far2 = k.f_bin(OP_F_MUL, k.t_f32, far, far);
    let thin = k.f(0.0025);
    let r2 = k.f_bin(OP_F_MUL, k.t_f32, far2, thin);
    let quarter = k.f(0.25);
    let r2 = k.f_bin(OP_F_ADD, k.t_f32, r2, quarter);
    let quarter_r2 = k.f_bin(OP_F_MUL, k.t_f32, r2, quarter);
    let cells = k.arg_u64(11);
    let zero = k.c(0);
    let one = k.c(1);
    let none = k.f(0.0);
    let nothing = k.splat(none);
    let entry = k.entry;
    let header = k.id();
    let body = k.id();
    let cont = k.id();
    let merge = k.id();
    let next = k.id();
    let whole_next = k.id();
    let toward_next = k.id();
    let light_next = k.id();
    let red_next = k.id();
    let green_next = k.id();
    let blue_next = k.id();
    k.b.inst(OP_BRANCH, &[header]);
    k.label(header);
    let i = k.b.op_res(OP_PHI, k.t_u32, &[zero, entry, next, cont]);
    let whole = k.b.op_res(OP_PHI, k.t_f32, &[none, entry, whole_next, cont]);
    let toward = k.b.op_res(OP_PHI, k.t_v3f, &[nothing, entry, toward_next, cont]);
    let light = k.b.op_res(OP_PHI, k.t_v3f, &[nothing, entry, light_next, cont]);
    let red = k.b.op_res(OP_PHI, k.t_v3f, &[nothing, entry, red_next, cont]);
    let green = k.b.op_res(OP_PHI, k.t_v3f, &[nothing, entry, green_next, cont]);
    let blue = k.b.op_res(OP_PHI, k.t_v3f, &[nothing, entry, blue_next, cont]);
    let limit = k.c(CELLS);
    let less = k.cmp(OP_ULESS_THAN, k.t_bool, i, limit);
    k.b.inst(OP_LOOP_MERGE, &[merge, cont, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[less, body, merge]);
    k.label(body);
    // The cell's light, and where it lies.
    let at_light = k.offset(cells, i, 16);
    let kept = k.load_v4f(at_light);
    let own = k.xyz(kept);
    let after = k.c(CELLS + 1);
    let placed = k.i_bin(OP_IADD, k.t_u32, i, after);
    let at_place = k.offset(cells, placed, 16);
    let cell = k.load_v4f(at_place);
    let there = k.xyz(cell);
    let d = k.f_bin(OP_F_SUB, k.t_v3f, there, point);
    let dd = k.dot(d, d);
    let denom = k.f_bin(OP_F_ADD, k.t_f32, dd, r2);
    let reach = k.part(k.t_f32, cell, 3);
    let w = k.f_bin(OP_F_DIV, k.t_f32, reach, denom);
    let wide = k.f_bin(OP_F_ADD, k.t_f32, dd, quarter_r2);
    let length = k.glsl(k.t_f32, GLSL_INVERSE_SQRT, &[wide]);
    let length = k.splat(length);
    let dir = k.f_bin(OP_F_MUL, k.t_v3f, d, length);
    k.b.inst(OP_F_ADD, &[k.t_f32, whole_next, whole, w]);
    let all = k.splat(w);
    k.glsl_to(k.t_v3f, toward_next, GLSL_FMA, &[all, dir, toward]);
    k.glsl_to(k.t_v3f, light_next, GLSL_FMA, &[all, own, light]);
    for (to, colour, part) in [(red_next, red, 0u32), (green_next, green, 1), (blue_next, blue, 2)] {
        let channel = k.part(k.t_f32, own, part);
        let by = k.f_bin(OP_F_MUL, k.t_f32, w, channel);
        let by = k.splat(by);
        k.glsl_to(k.t_v3f, to, GLSL_FMA, &[by, dir, colour]);
    }
    k.b.inst(OP_BRANCH, &[cont]);
    k.label(cont);
    k.b.inst(OP_IADD, &[k.t_u32, next, i, one]);
    k.b.inst(OP_BRANCH, &[header]);
    k.label(merge);
    let tiny = k.f(1e-6);
    let whole = k.max(k.t_f32, whole, tiny);
    let whole = k.splat(whole);
    let light = k.f_bin(OP_F_DIV, k.t_v3f, light, whole);
    let toward = k.f_bin(OP_F_DIV, k.t_v3f, toward, whole);
    let across = k.c(PX);
    let row = k.i_bin(OP_IMUL, k.t_u32, y, across);
    let column = k.i_bin(OP_IADD, k.t_u32, row, x);
    let three = k.c(3);
    let first = k.i_bin(OP_IMUL, k.t_u32, column, three);
    let points = k.arg_u64(17);
    let mut mean = [0u32; 3];
    for (part, to) in mean.iter_mut().enumerate() {
        *to = k.part(k.t_f32, light, part as u32);
    }
    for (bent, part) in [(red, 0usize), (green, 1), (blue, 2)] {
        let bent = k.f_bin(OP_F_DIV, k.t_v3f, bent, whole);
        let bend = k.scaled(toward, mean[part]);
        let value = k.f_bin(OP_F_SUB, k.t_v3f, bent, bend);
        let x = k.part(k.t_f32, value, 0);
        let y = k.part(k.t_f32, value, 1);
        let z = k.part(k.t_f32, value, 2);
        let value = k.construct(k.t_v4f, &[x, y, z, mean[part]]);
        let step = k.c(part as u32);
        let index = k.i_bin(OP_IADD, k.t_u32, first, step);
        let at = k.offset(points, index, 16);
        k.store_v4f(at, value);
    }
    k.finish()
}

/// The diffuse light raised to the estimate and bounded: what the title's program left counts as far
/// as it can be true (no more than `most` times the estimate's light; magenta is no light), and never
/// less than the estimate, times the level asked for. With `bound_only` (the title's rays find
/// something, as here): only bounded, never raised.
pub(super) fn raise(bound_only: bool) -> Vec<u32> {
    let mut k = K::new([8, 8, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let past_x = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, x, width);
    let past_y = k.cmp(OP_UGREATER_THAN_EQUAL, k.t_bool, y, height);
    let outside = k.either(past_x, past_y);
    let merge = k.block(outside);
    k.leave();
    k.label(merge);
    let half = k.f(0.5);
    let one = k.f(1.0);
    let right = k.u_to_f(x);
    let down = k.u_to_f(y);
    // Which four points around the texel are read is moved a little from texel to texel.
    let along = k.f(0.06711056);
    let away = k.f(0.00583715);
    let a = k.f_bin(OP_F_MUL, k.t_f32, right, along);
    let b = k.f_bin(OP_F_MUL, k.t_f32, down, away);
    let both = k.f_bin(OP_F_ADD, k.t_f32, a, b);
    let both = k.fract(both);
    let wide = k.f(52.9829189);
    let noise = k.f_bin(OP_F_MUL, k.t_f32, both, wide);
    let noise = k.fract(noise);
    let sway = k.f_bin(OP_F_SUB, k.t_f32, noise, half);
    let sway = k.f_bin(OP_F_MUL, k.t_f32, sway, half);
    let wf = k.u_to_f(width);
    let hf = k.u_to_f(height);
    let across = k.f(PX as f32);
    let depth = k.f(PY as f32);
    let gx = k.f_bin(OP_F_ADD, k.t_f32, right, half);
    let gx = k.f_bin(OP_F_DIV, k.t_f32, gx, wf);
    let gx = k.f_bin(OP_F_MUL, k.t_f32, gx, across);
    let gx = k.f_bin(OP_F_SUB, k.t_f32, gx, half);
    let gx = k.f_bin(OP_F_ADD, k.t_f32, gx, sway);
    let gy = k.f_bin(OP_F_ADD, k.t_f32, down, half);
    let gy = k.f_bin(OP_F_DIV, k.t_f32, gy, hf);
    let gy = k.f_bin(OP_F_MUL, k.t_f32, gy, depth);
    let gy = k.f_bin(OP_F_SUB, k.t_f32, gy, half);
    let gy = k.f_bin(OP_F_ADD, k.t_f32, gy, sway);
    let gx_floor = k.glsl(k.t_f32, GLSL_FLOOR, &[gx]);
    let gy_floor = k.glsl(k.t_f32, GLSL_FLOOR, &[gy]);
    let gx0 = k.b.op_res(OP_CONVERT_F_TO_S, k.t_i32, &[gx_floor]);
    let gy0 = k.b.op_res(OP_CONVERT_F_TO_S, k.t_i32, &[gy_floor]);
    let fx = k.f_bin(OP_F_SUB, k.t_f32, gx, gx_floor);
    let fy = k.f_bin(OP_F_SUB, k.t_f32, gy, gy_floor);
    let one_fx = k.f_bin(OP_F_SUB, k.t_f32, one, fx);
    let one_fy = k.f_bin(OP_F_SUB, k.t_f32, one, fy);
    // The four points around, those at the texel's depth first: every point as far as the next.
    let points = k.arg_u64(17);
    let none = k.f(0.0);
    let zero = k.splat4(none);
    let mut sr = zero;
    let mut sg = zero;
    let mut sb = zero;
    let mut sum = none;
    let tiny = k.f(1e-3);
    let hundredth = k.f(0.02);
    let none_i = k.s(0);
    let step = k.s(1);
    let last_x = k.s(PX as i32 - 1);
    let last_y = k.s(PY as i32 - 1);
    let across = k.c(PX);
    let three = k.c(3);
    let sixteen = k.u64c(16);
    for (over, beside, by, bx) in [(0, 0, one_fy, one_fx), (0, 1, one_fy, fx), (1, 0, fy, one_fx), (1, 1, fy, fx)] {
        let mut qx = gx0;
        let mut qy = gy0;
        if beside == 1 {
            qx = k.i_bin(OP_IADD, k.t_i32, qx, step);
        }
        if over == 1 {
            qy = k.i_bin(OP_IADD, k.t_i32, qy, step);
        }
        let qx = k.glsl(k.t_i32, GLSL_SCLAMP, &[qx, none_i, last_x]);
        let qy = k.glsl(k.t_i32, GLSL_SCLAMP, &[qy, none_i, last_y]);
        let qx = k.b.op_res(OP_BITCAST, k.t_u32, &[qx]);
        let qy = k.b.op_res(OP_BITCAST, k.t_u32, &[qy]);
        let row = k.i_bin(OP_IMUL, k.t_u32, qy, across);
        let column = k.i_bin(OP_IADD, k.t_u32, row, qx);
        let first = k.i_bin(OP_IMUL, k.t_u32, column, three);
        let share = k.f_bin(OP_F_MUL, k.t_f32, bx, by);
        let share = k.f_bin(OP_F_ADD, k.t_f32, share, tiny);
        let weight = k.f_bin(OP_F_DIV, k.t_f32, share, hundredth);
        let by = k.splat4(weight);
        let at = k.offset(points, first, 16);
        let pr = k.load_v4f(at);
        sr = k.fma4(by, pr, sr);
        let at = k.add64(at, sixteen);
        let pg = k.load_v4f(at);
        sg = k.fma4(by, pg, sg);
        let at = k.add64(at, sixteen);
        let pb = k.load_v4f(at);
        sb = k.fma4(by, pb, sb);
        sum = k.f_bin(OP_F_ADD, k.t_f32, sum, weight);
    }
    let sr_w = k.part(k.t_f32, sr, 3);
    let sg_w = k.part(k.t_f32, sg, 3);
    let sb_w = k.part(k.t_f32, sb, 3);
    let all = k.construct(k.t_v3f, &[sr_w, sg_w, sb_w]);
    let sum = k.splat(sum);
    let all = k.f_bin(OP_F_DIV, k.t_v3f, all, sum);
    let sr_z = k.part(k.t_f32, sr, 2);
    let sg_z = k.part(k.t_f32, sg, 2);
    let sb_z = k.part(k.t_f32, sb, 2);
    let towards = k.construct(k.t_v3f, &[sr_z, sg_z, sb_z]);
    // The surface faces the eye (every point as far as the next): the light of what lies ahead of
    // it counts, the light of what lies behind it does not.
    let more = k.f(1.2);
    let towards = k.scaled(towards, more);
    let towards = k.b.op_res(OP_F_NEGATE, k.t_v3f, &[towards]);
    let towards = k.f_bin(OP_F_DIV, k.t_v3f, towards, sum);
    let found = k.f_bin(OP_F_ADD, k.t_v3f, all, towards);
    // Not far from the light about, colour for colour.
    let fifth = k.f(0.2);
    let two_half = k.f(2.5);
    let low = k.scaled(all, fifth);
    let high = k.scaled(all, two_half);
    let found = k.glsl(k.t_v3f, GLSL_FCLAMP, &[found, low, high]);
    // A fifth of the room's light, and the level asked for.
    let cells = k.arg_u64(11);
    let last = k.c(CELLS);
    let room_at = k.offset(cells, last, 16);
    let kept = k.load_v4f(room_at);
    // Until the light around was measured once, the light stays as the title keeps it.
    let merge = never_measured(&mut k, kept);
    k.leave();
    k.label(merge);
    let room = k.xyz(kept);
    let found = k.mix(found, room, fifth);
    let level = k.arg_f32(15);
    let found = k.scaled(found, level);
    // A colour that holds no number or an infinity is no light.
    let wild = k.wild(found);
    let black = k.splat(none);
    let found = k.glsl(k.t_v3f, GLSL_FMAX, &[found, black]);
    let found = k.select(k.t_v3f, wild, black, found);
    // What the title's program left.
    let image = k.image();
    let coord = k.construct(k.t_v2u, &[x, y]);
    let texel = k.read(image, coord);
    let words = k.words(texel);
    let word = k.part(k.t_u32, words, 0);
    let was = k.unpack(word);
    // Magenta (green far below red and blue) is what the probes' memory held, not light. Made of
    // what the bounds' kernels are made of, which the card answers right (runs 17 and 18: with the
    // smaller of two floats from GLSL's `FMin`, then from a less-than and a choice, and the two
    // answers joined by `LogicalAnd`, every texel with red or blue over 0.02 was taken for it).
    let r = k.part(k.t_f32, was, 0);
    let g = k.part(k.t_f32, was, 1);
    let b = k.part(k.t_f32, was, 2);
    let no_r = k.b.op_res(OP_F_NEGATE, k.t_f32, &[r]);
    let no_b = k.b.op_res(OP_F_NEGATE, k.t_f32, &[b]);
    let least = k.max(k.t_f32, no_r, no_b);
    let least = k.b.op_res(OP_F_NEGATE, k.t_f32, &[least]);
    let low = k.f_bin(OP_F_MUL, k.t_f32, least, half);
    let high = k.max(k.t_f32, r, b);
    let green_low = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, low, g);
    let faint = k.f(0.02);
    let strong = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, high, faint);
    let first = k.select(k.t_f32, green_low, one, none);
    let second = k.select(k.t_f32, strong, one, none);
    let both = k.f_bin(OP_F_MUL, k.t_f32, first, second);
    let magenta = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, both, half);
    let keep = k.select(k.t_f32, magenta, none, one);
    let was = k.scaled(was, keep);
    // No more than `most` times the estimate's light.
    let most = k.arg_f32(16);
    let top = k.luma(found);
    let top = k.f_bin(OP_F_MUL, k.t_f32, top, most);
    let tiny = k.f(1e-6);
    let top = k.max(k.t_f32, top, tiny);
    let has = k.luma(was);
    let under = k.max(k.t_f32, has, tiny);
    let scale = k.f_bin(OP_F_DIV, k.t_f32, top, under);
    let over_top = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, one, scale);
    let scale = k.select(k.t_f32, over_top, scale, one);
    let was = k.scaled(was, scale);
    // Near surfaces (every one here, as far as the pass can tell) take the larger of the two, or
    // only what was there, bounded.
    let out = if bound_only { was } else { k.glsl(k.t_v3f, GLSL_FMAX, &[was, found]) };
    let word = k.pack(out);
    let zero = k.c(0);
    let words = k.construct(k.t_v4u, &[word, zero, zero, zero]);
    let texel = k.texel(words);
    k.write(image, coord, texel);
    k.finish()
}
