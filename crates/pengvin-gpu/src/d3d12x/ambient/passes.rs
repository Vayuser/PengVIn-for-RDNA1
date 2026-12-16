//! The passes: the radiance image to cells and their mean, the reflections bounded, a volume's
//! light bounded, the diffuse light raised to an estimate of it and bounded, a buffer copied out.
//! The reference's HLSL (`ambient.rs` of Leonida_v540), in SPIR-V.

use std::sync::OnceLock;

use super::spv::*;
use super::{CELLS, CX, CY, PX, PY};
use crate::vk::retile::spv::{
    DIM_2D, DIM_3D, OP_BRANCH, OP_BRANCH_CONDITIONAL, OP_IADD, OP_IMUL, OP_ISUB, OP_LOOP_MERGE, OP_PHI,
    OP_SHIFT_RIGHT_LOGICAL, OP_UGREATER_THAN_EQUAL, OP_ULESS_THAN,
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

/// A colour made no brighter than `ceiling` of light (the reference's `cap_luma`): scaled down
/// where its light is over it, kept where it is not. Only emitted where a caller asks for it.
fn capped(k: &mut K, v: u32, ceiling: u32) -> u32 {
    let has = k.luma(v);
    let over = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, has, ceiling);
    let tiny = k.f(1e-6);
    let safe = k.max(k.t_f32, has, tiny);
    let to = k.f_bin(OP_F_DIV, k.t_f32, ceiling, safe);
    let one = k.f(1.0);
    let scale = k.select(k.t_f32, over, to, one);
    k.scaled(v, scale)
}

/// The v2 raise combiner's gain (`PENGVIN_AMBIENT_GAIN`, once): a finite setting clamped to
/// `1.0..=8.0`, else the default `1.0` (measured calibration, FixB Step 4: the earlier `3.5`
/// over-raised the leftover against the estimate). Read only where the v2 combiner is built.
fn ambient_gain() -> f32 {
    static GAIN: OnceLock<f32> = OnceLock::new();
    *GAIN.get_or_init(|| parse_gain(std::env::var("PENGVIN_AMBIENT_GAIN").ok().as_deref()))
}

/// [`ambient_gain`] from its setting: finite and clamped, else `1.0` (unset, unparsable, or a
/// non-finite value such as `inf`; the measured default, FixB Step 4).
fn parse_gain(raw: Option<&str>) -> f32 {
    raw.and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(1.0, |v| v.clamp(1.0, 8.0))
}

/// The target light of the v2 raise combiner, in scalars (the pure form of [`gain_combined`],
/// which emits the same steps): `max(was * gain, found)`, soft-kneed and clamped.
#[allow(dead_code)] // the emitted form is `gain_combined`; this one is what the tests pin
fn gain_target_luma(was_luma: f32, found_luma: f32, room_luma: f32, most: f32, gain: f32, no_ray: bool) -> Option<f32> {
    // Black (or no-number) leftover light has no chroma to preserve: the caller falls back.
    if !was_luma.is_finite() || was_luma <= 1e-4 {
        return None;
    }
    let found = if found_luma.is_finite() { found_luma.max(0.0) } else { 0.0 };
    let room = if room_luma.is_finite() { room_luma.max(0.0) } else { 0.0 };
    let gain = if gain.is_finite() { gain.clamp(1.0, 8.0) } else { 1.0 };
    let most = if most.is_finite() { most } else { 1.0 };
    // The existing most cap (`top`): `found` times `most`, without rays at `min(most, 1.5)`
    // as the colour-for-colour ceiling above already took it; never under `found` itself.
    let most_eff = if no_ray { most.min(1.5) } else { most };
    let cap = (found * most_eff).max(found);
    let raw = (was_luma * gain).max(found);
    // Soft knee at the room's brightness, in the reference's shape (its estimate clamped to a
    // band about the light around, its colours capped in light): the excess over the room is
    // compressed toward the cap as asymptote, `excess * headroom / (headroom + excess)`, so a
    // target far over the room gains less and less and never passes the cap. At or under the
    // room, or with no headroom, the raw target stands.
    let excess = raw - room;
    let headroom = cap - room;
    let kneed = if excess > 0.0 && headroom > 0.0 {
        room + excess * headroom / (headroom + excess)
    } else {
        raw
    };
    // Never under the estimate (the floor the larger-of-the-two combiner guaranteed), never
    // over the cap.
    Some(kneed.max(found).min(cap))
}

/// The v2 raise combiner emitted: the title's leftover light scaled by one ratio — its
/// `R:G:B` kept whole — to [`gain_target_luma`] of its light, in place of the larger of the
/// two colours. Black leftover light (`<= 1e-4`) keeps that larger-of-the-two fall-back, the
/// room-mean floor path (`found`, floor already in it). `room` is the room colour as the
/// passes read it (`room_clean`); its light under 0 is 0.
fn gain_combined(k: &mut K, was: u32, found: u32, room: u32, no_ray: bool, gain: f32) -> u32 {
    let was_luma = k.luma(was);
    let found_luma = k.luma(found);
    let tyf = k.t_f32;
    let room_l = k.luma(room);
    let zero_f = k.f(0.0);
    let room_luma = k.max(tyf, room_l, zero_f);
    let most = k.arg_f32(16);
    let tyf = k.t_f32;
    let most_cap = k.f(1.5);
    let most_eff = if no_ray { k.min(tyf, most, most_cap) } else { most };
    let cap0 = k.f_bin(OP_F_MUL, k.t_f32, found_luma, most_eff);
    let cap = k.max(k.t_f32, cap0, found_luma);
    let tyf = k.t_f32;
    let gain_f = k.f(gain);
    let gained = k.f_bin(OP_F_MUL, tyf, was_luma, gain_f);
    let raw = k.max(k.t_f32, gained, found_luma);
    let excess = k.f_bin(OP_F_SUB, k.t_f32, raw, room_luma);
    let headroom = k.f_bin(OP_F_SUB, k.t_f32, cap, room_luma);
    // The knee's excess, then the excess or the raw target where the knee cannot apply.
    let denom = k.f_bin(OP_F_ADD, k.t_f32, headroom, excess);
    let prod = k.f_bin(OP_F_MUL, k.t_f32, excess, headroom);
    let kneed_excess = k.f_bin(OP_F_DIV, k.t_f32, prod, denom);
    let zero = k.f(0.0);
    let over_room = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, excess, zero);
    let knee_or_excess = k.select(k.t_f32, over_room, kneed_excess, excess);
    let has_head = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, headroom, zero);
    // Past the room, the (possibly kneed) excess added back; with no headroom, the raw target.
    let tyf = k.t_f32;
    let past_room = k.f_bin(OP_F_ADD, tyf, room_luma, knee_or_excess);
    let kneed = k.select(tyf, has_head, past_room, raw);
    let tyf = k.t_f32;
    let floor_t = k.max(tyf, kneed, found_luma);
    let target = k.min(tyf, floor_t, cap);
    let eps = k.f(1e-4);
    let over_eps = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, was_luma, eps);
    let safe = k.max(k.t_f32, was_luma, eps);
    let ratio = k.f_bin(OP_F_DIV, k.t_f32, target, safe);
    let gained = k.scaled(was, ratio);
    let fallback = k.glsl(k.t_v3f, GLSL_FMAX, &[was, found]);
    k.select(k.t_v3f, over_eps, gained, fallback)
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
        // Leonida parity (S4): negative radiance counts as no light, clamped
        // before the luma cap below (the wild/Inf handling after it is unchanged).
        let light = k.glsl(k.t_v3f, GLSL_FMAX, &[light, nothing]);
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
/// the first time. With the v2 room hold (`hold_fall`, no host structures standing in) the mean
/// falls at a quarter of its rising rate, so a lamp leaving the view does not darken the room at
/// once (the reference's `HOLD`); off, the share is the same both ways, as it was.
pub(super) fn mean(hold_fall: bool) -> Vec<u32> {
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
    let way = if hold_fall {
        let now_light = k.luma(now);
        let was_light = k.luma(was);
        let darker = k.cmp(OP_F_ORD_LESS_THAN, k.t_bool, now_light, was_light);
        let quarter = k.f(0.25);
        let slow = k.f_bin(OP_F_MUL, k.t_f32, follow, quarter);
        let kept_way = k.select(k.t_f32, darker, slow, follow);
        k.select(k.t_f32, kept_before, kept_way, whole)
    } else {
        k.select(k.t_f32, kept_before, follow, whole)
    };
    let mixed = k.mix(was, now, way);
    let r = k.part(k.t_f32, mixed, 0);
    let g = k.part(k.t_f32, mixed, 1);
    let b = k.part(k.t_f32, mixed, 2);
    let out = k.construct(k.t_v4f, &[r, g, b, whole]);
    k.store_v4f(kept_at, out);
    k.finish()
}

/// The reflections bounded: pulled towards their own light where a colour is far from it, and never
/// brighter than the cap times the light around. With a specular miss (`miss`, the v2 stand-in's
/// `share,sky`) a texel over that cap — the sky a ray that found nothing leaves, indoors far
/// brighter than the room — is replaced by the estimate instead: `share` of the room's light,
/// with `sky` of the title's texel kept under it and made no brighter than the estimate (the
/// reference's `mix_specular` over its depth-free estimate; a `CS_RayMiss` pass of its own is
/// not followed here, see `ambient.rs`). Off (`None`), the pass is as it was.
pub(super) fn guard(miss: Option<(f32, f32)>) -> Vec<u32> {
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
    // The texel as the pull left it, before the cap scaled it: the miss replacement's sky.
    let pulled = c;
    let c = k.f_bin(OP_F_MUL, k.t_v3f, c, by);
    let c = if let Some((share, sky)) = miss {
        let zero3 = k.splat(zero);
        let room_rgb = k.xyz(kept);
        let room_pos = k.glsl(k.t_v3f, GLSL_FMAX, &[room_rgb, zero3]);
        let ty3 = k.t_v3f;
        let wild_room = k.wild(room_rgb);
        let room_clean = k.select(ty3, wild_room, zero3, room_pos);
        let share_f = k.f(share);
        let estimate = k.scaled(room_clean, share_f);
        let ceiling = k.luma(estimate);
        let sky_kept = capped(&mut k, pulled, ceiling);
        let sky_kept = k.glsl(k.t_v3f, GLSL_FMIN, &[sky_kept, estimate]);
        let sky_f = k.f(sky);
        let replaced = k.mix(estimate, sky_kept, sky_f);
        // Still never brighter than the cap times the light around.
        let replaced = capped(&mut k, replaced, cap);
        k.select(k.t_v3f, over, replaced, c)
    } else {
        c
    };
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

/// `|v|`: the larger of `v` and its negation (no absolute-value verb is taken).
fn absf(k: &mut K, v: u32) -> u32 {
    let neg = k.b.op_res(OP_F_NEGATE, k.t_f32, &[v]);
    k.max(k.t_f32, v, neg)
}

/// `a cross b` of three floats, part for part.
fn cross3(k: &mut K, a: u32, b: u32) -> u32 {
    let tyf = k.t_f32;
    let ax = k.part(tyf, a, 0);
    let ay = k.part(tyf, a, 1);
    let az = k.part(tyf, a, 2);
    let bx = k.part(tyf, b, 0);
    let by = k.part(tyf, b, 1);
    let bz = k.part(tyf, b, 2);
    let t1 = k.f_bin(OP_F_MUL, tyf, ay, bz);
    let t2 = k.f_bin(OP_F_MUL, tyf, az, by);
    let x = k.f_bin(OP_F_SUB, tyf, t1, t2);
    let t1 = k.f_bin(OP_F_MUL, tyf, az, bx);
    let t2 = k.f_bin(OP_F_MUL, tyf, ax, bz);
    let y = k.f_bin(OP_F_SUB, tyf, t1, t2);
    let t1 = k.f_bin(OP_F_MUL, tyf, ax, by);
    let t2 = k.f_bin(OP_F_MUL, tyf, ay, bx);
    let z = k.f_bin(OP_F_SUB, tyf, t1, t2);
    k.construct(k.t_v3f, &[x, y, z])
}

/// The point seen at the texel `(x+dx, y+dy)`, clamped to the image (signed, as the reference's
/// `seen` clamps its texel): a neighbour of the texel `(x, y)` of `width` x `height`.
fn seen_at(k: &mut K, x: u32, dx: i32, y: u32, dy: i32, width: u32, height: u32, with_depth: bool) -> u32 {
    let xi = k.b.op_res(OP_BITCAST, k.t_i32, &[x]);
    let yi = k.b.op_res(OP_BITCAST, k.t_i32, &[y]);
    let tyi = k.t_i32;
    let dxs = k.s(dx);
    let qx = k.i_bin(OP_IADD, tyi, xi, dxs);
    let dys = k.s(dy);
    let qy = k.i_bin(OP_IADD, tyi, yi, dys);
    let zero_i = k.s(0);
    let one_i = k.s(1);
    let wi = k.b.op_res(OP_BITCAST, k.t_i32, &[width]);
    let hi = k.b.op_res(OP_BITCAST, k.t_i32, &[height]);
    let last_x = k.i_bin(OP_ISUB, k.t_i32, wi, one_i);
    let last_y = k.i_bin(OP_ISUB, k.t_i32, hi, one_i);
    let qx = k.glsl(k.t_i32, GLSL_SCLAMP, &[qx, zero_i, last_x]);
    let qy = k.glsl(k.t_i32, GLSL_SCLAMP, &[qy, zero_i, last_y]);
    let qx = k.b.op_res(OP_BITCAST, k.t_u32, &[qx]);
    let qy = k.b.op_res(OP_BITCAST, k.t_u32, &[qy]);
    seen(k, qx, qy, width, height, width, height, with_depth)
}

/// The twelve taps of the creases' shade (the reference's `AO_OFFSETS`).
const AO_OFFSETS: [(f32, f32); 12] = [
    (0.2041241452, 0.0),
    (-0.2606992121, 0.2388219437),
    (0.0399039924, -0.4546878102),
    (0.3285948361, 0.4285931641),
    (-0.6030114935, -0.1066636711),
    (0.5712246176, -0.3633672655),
    (-0.1910626154, 0.7107473135),
    (0.7905572032, 0.2887085760),
    (-0.8224417843, 0.3394940030),
    (0.3964696782, -0.8472377436),
    (-0.2340041582, 0.8704838045),
    (0.2929848062, 0.9340734643),
];

/// The point a thread sees at the texel it stands for (a grid of `across` x `down` over an image of
/// `width` x `height`), in metres from the eye (x right, y up, z away): the reference's `seen`, the
/// eye 0.1 m near and 0.45 the half of the view's height a metre away. As in the reference's default,
/// where its view of the depth is the stencil plane and nothing of the depth is read, every point is
/// the farthest away it takes: 1,000 m. So no shade in creases, and every cell weighs alike.
/// With a resolved depth view the raise's depth block below takes its points from this same
/// `seen` (and so its normal, weights and shade are already in the reference's form); the depth
/// texel itself reaches `seen` only when the list side binds the resolved view beside the
/// image — until then every point here stays at the far plane and those forms compute to the
/// values above (`open` 1, weights by the constant denominator).
fn seen(k: &mut K, x: u32, y: u32, width: u32, height: u32, across: u32, down: u32, with_depth: bool) -> u32 {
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
    // With a resolved depth view (list side binds it via `depth_at`): the texel's own
    // depth, unprojected as the reference's `seen` (near 0.1 m, capped at the far
    // plane); a zero address (stencil fallback) keeps every point at the far plane.
    let z = if with_depth {
        let tyf = k.t_f32;
        let tyu64 = k.t_u64;
        let va = k.arg_u64(18);
        let zero64 = k.u64c(0);
        let is_zero = k.cmp(OP_I_EQUAL, k.t_bool, va, zero64);
        // Depth texel through a raw-descriptor load (RADV.raw_desc UAV_LOAD)
        // on the raw depth record (depth_sharp members 19..26), at the
        // image-scaled texel (px, py) this grid point stands for; .x holds
        // the depth copy. A zero depth_at (stencil fallback) selects far
        // below, whatever the load answers for the zero record.
        let mut desc = [0u32; 8];
        for (i, word) in desc.iter_mut().enumerate() {
            *word = k.arg_u32(19 + i as u32);
        }
        let image = k.construct(k.t_v8u, &desc);
        let coord = k.construct(k.t_v2u, &[px, py]);
        let texel = k.read(image, coord);
        let d = k.part(tyf, texel, 0);
        let near = k.f(0.1);
        let eps = k.f(1e-7);
        let dmax = k.max(tyf, d, eps);
        let zraw = k.f_bin(OP_F_DIV, tyf, near, dmax);
        let zdepth = k.min(tyf, zraw, far);
        k.select(tyf, is_zero, far, zdepth)
    } else {
        far
    };
    // ndc.x * tan_y * size.x / size.y * z
    let right = k.f_bin(OP_F_MUL, k.t_f32, nx, tan_y);
    let right = k.f_bin(OP_F_MUL, k.t_f32, right, wf);
    let right = k.f_bin(OP_F_DIV, k.t_f32, right, hf);
    let right = k.f_bin(OP_F_MUL, k.t_f32, right, z);
    // -ndc.y * tan_y * z
    let up = k.b.op_res(OP_F_NEGATE, k.t_f32, &[ny]);
    let up = k.f_bin(OP_F_MUL, k.t_f32, up, tan_y);
    let up = k.f_bin(OP_F_MUL, k.t_f32, up, z);
    k.construct(k.t_v3f, &[right, up, z])
}

/// Where the cells lie, for the gather: a grid of [`CX`] x [`CY`] over the light's image.
pub(super) fn place(with_depth: bool) -> Vec<u32> {
    let mut k = K::new([8, 4, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let point = seen(&mut k, x, y, width, height, CX, CY, with_depth);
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
pub(super) fn gather(with_depth: bool) -> Vec<u32> {
    let mut k = K::new([8, 2, 1], DIM_2D);
    let x = k.gid(0);
    let y = k.gid(1);
    let width = k.arg_u32(8);
    let height = k.arg_u32(9);
    let point = seen(&mut k, x, y, width, height, PX, PY, with_depth);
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
///
/// With the v2 no-ray switches (`no_ray`, no host structures standing in): the room's slow mean is
/// held for `hold` of the light and the room's own light counted no higher than the estimate's
/// (the reference's `MEAN_SHARE` under `no_ray`); dark scenes keep a floor of
/// `min(floor, max(min(floor, 0.01), room * 0.25))`, tinted by the room's chroma — the depth shade
/// it is multiplied by in the reference is `1` here, as these passes read no depth —; and what the
/// title's probes left is capped colour for colour at `min(most, 1.5)` of the estimate, not by its
/// light alone. Off, the pass is as it was (the fifth, no floor, bounded by light).
///
/// With the v2 stand-in on (either ray state, and not `bound_only`), the two lights are combined
/// by one ratio on the leftover's colour (`gain_combined`, `PENGVIN_AMBIENT_GAIN` default `1.0`)
/// instead of taking the larger colour for colour: black leftover keeps the larger-of fallback.
///
/// With a resolved depth view (`with_depth`: the v2 stand-in, and `ambient::depth_on()`), the
/// estimate is taken between the four points around at its own depth first, along the surface's
/// real normal, and shaded in creases by `open` (strength `strength`, radius `radius` metres,
/// `ambient::shade`): the raise and the floor alike are times `open`. All of it off, the face
/// toward the eye and the constant denominator stand, as they always have.
pub(super) fn raise(bound_only: bool, _hold: f32, floor: f32, no_ray: bool, with_depth: bool, strength: f32, radius: f32) -> Vec<u32> {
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
    // S4 seen() probe (diagnostic, Raise only): sampled threads (rows at
    // height>>3 and height>>1, cols at width>>3 steps, at most 16 slots)
    // duplicate the seen() raw-descriptor depth load and store
    // float4(raw, z_m, px, py) to the readback slots after the cells
    // (ambient::PROBE_AT). Baked only with depth; seen() logic untouched.
    if with_depth {
        let tyu = k.t_u32;
        let tyf = k.t_f32;
        let c0 = k.c(0);
        let c1 = k.c(1);
        let c3 = k.c(3);
        let c8 = k.c(8);
        let h3 = k.i_bin(OP_SHIFT_RIGHT_LOGICAL, tyu, height, c3);
        let h1 = k.i_bin(OP_SHIFT_RIGHT_LOGICAL, tyu, height, c1);
        let step = k.i_bin(OP_SHIFT_RIGHT_LOGICAL, tyu, width, c3);
        let on_lo = k.cmp(OP_I_EQUAL, k.t_bool, y, h3);
        let on_hi = k.cmp(OP_I_EQUAL, k.t_bool, y, h1);
        let on_row = k.either(on_lo, on_hi);
        let row_idx = k.select(tyu, on_hi, c1, c0);
        let mut col_idx = c8;
        let step_zero = k.cmp(OP_I_EQUAL, k.t_bool, step, c0);
        let mut col_hit = step_zero;
        for ci in 1..=7u32 {
            let cci = k.c(ci);
            let cim1 = k.c(ci - 1);
            let cx = k.i_bin(OP_IMUL, tyu, step, cci);
            let hit = k.cmp(OP_I_EQUAL, k.t_bool, x, cx);
            col_idx = k.select(tyu, hit, cim1, col_idx);
            col_hit = k.either(col_hit, hit);
        }
        let sampled = k.select(k.t_bool, on_row, col_hit, step_zero);
        let probe_merge = k.block(sampled);
        let mut desc = [0u32; 8];
        for (i, word) in desc.iter_mut().enumerate() {
            *word = k.arg_u32(19 + i as u32);
        }
        let pimage = k.construct(k.t_v8u, &desc);
        let coord = k.construct(k.t_v2u, &[x, y]);
        let texel = k.read(pimage, coord);
        let draw = k.part(tyf, texel, 0);
        let eps = k.f(1e-6);
        let dmax = k.max(tyf, draw, eps);
        let near01 = k.f(0.1);
        let far1000 = k.f(1000.0);
        let zraw = k.f_bin(OP_F_DIV, tyf, near01, dmax);
        let z_m = k.min(tyf, zraw, far1000);
        let slot = k.i_bin(OP_IMUL, tyu, row_idx, c8);
        let slot = k.i_bin(OP_IADD, tyu, slot, col_idx);
        let after = k.c(CELLS + 1);
        let index = k.i_bin(OP_IADD, tyu, after, slot);
        let cells = k.arg_u64(11);
        let at = k.offset(cells, index, 16);
        let px_f = k.u_to_f(x);
        let py_f = k.u_to_f(y);
        let value = k.construct(k.t_v4f, &[draw, z_m, px_f, py_f]);
        k.store_v4f(at, value);
        k.leave();
        k.label(probe_merge);
    }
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
    // With depth: this surface's point, its normal (from the depth around it, across the nearer
    // neighbours, flipped to face the eye), its depth, and how open it is — the reference's
    // `seen` neighbours and beloooo's taps, jittered by the texel's sway in place of its spin.
    // Off: none of it is emitted, and the face toward the eye below stands.
    let (centre_z, normal, open) = if with_depth {
        let c_point = seen_at(&mut k, x, 0, y, 0, width, height, with_depth);
        let cz = k.part(k.t_f32, c_point, 2);
        let l_point = seen_at(&mut k, x, -1, y, 0, width, height, with_depth);
        let r_point = seen_at(&mut k, x, 1, y, 0, width, height, with_depth);
        let u_point = seen_at(&mut k, x, 0, y, -1, width, height, with_depth);
        let d_point = seen_at(&mut k, x, 0, y, 1, width, height, with_depth);
        let lz = k.part(k.t_f32, l_point, 2);
        let rz = k.part(k.t_f32, r_point, 2);
        let uz = k.part(k.t_f32, u_point, 2);
        let dz2 = k.part(k.t_f32, d_point, 2);
        let across_diff = k.f_bin(OP_F_SUB, k.t_f32, lz, cz);
        let across_abs = absf(&mut k, across_diff);
        let other_diff = k.f_bin(OP_F_SUB, k.t_f32, rz, cz);
        let other_abs = absf(&mut k, other_diff);
        let near_across = k.cmp(OP_F_ORD_LESS_THAN, k.t_bool, across_abs, other_abs);
        let ty3 = k.t_v3f;
        let d_sub1 = k.f_bin(OP_F_SUB, ty3, c_point, l_point);
        let d_sub2 = k.f_bin(OP_F_SUB, ty3, r_point, c_point);
        let dxv = k.select(ty3, near_across, d_sub1, d_sub2);
        let up_diff = k.f_bin(OP_F_SUB, k.t_f32, uz, cz);
        let up_abs = absf(&mut k, up_diff);
        let down_diff = k.f_bin(OP_F_SUB, k.t_f32, dz2, cz);
        let down_abs = absf(&mut k, down_diff);
        let near_up = k.cmp(OP_F_ORD_LESS_THAN, k.t_bool, up_abs, down_abs);
        let ty3 = k.t_v3f;
        let d_sub1 = k.f_bin(OP_F_SUB, ty3, c_point, u_point);
        let d_sub2 = k.f_bin(OP_F_SUB, ty3, d_point, c_point);
        let dyv = k.select(ty3, near_up, d_sub1, d_sub2);
        let n_raw = cross3(&mut k, dyv, dxv);
        let nx = k.part(k.t_f32, n_raw, 0);
        let ny = k.part(k.t_f32, n_raw, 1);
        let nz = k.part(k.t_f32, n_raw, 2);
        let tyf = k.t_f32;
        let neg_eps = k.f(-1e-9);
        let nz_biased = k.f_bin(OP_F_ADD, tyf, nz, neg_eps);
        let n_biased = k.construct(k.t_v3f, &[nx, ny, nz_biased]);
        let dot_n = k.dot(n_biased, n_biased);
        let tyf = k.t_f32;
        let eps6 = k.f(1e-6);
        let n_len2 = k.f_bin(OP_F_ADD, tyf, dot_n, eps6);
        let inv_len = k.glsl(k.t_f32, GLSL_INVERSE_SQRT, &[n_len2]);
        let n_unit = k.scaled(n_biased, inv_len);
        let facing = k.dot(n_unit, c_point);
        let away = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, facing, none);
        let n_neg = k.b.op_res(OP_F_NEGATE, k.t_v3f, &[n_unit]);
        let nrm = k.select(k.t_v3f, away, n_neg, n_unit);
        let open = if strength > 0.0 {
            // How far a tap at the radius reaches, in texels (capped), and whether taps count.
            let two_tan = k.f(0.9);
            let denom_r = k.f_bin(OP_F_MUL, k.t_f32, two_tan, cz);
            let tyf = k.t_f32;
            let eps6 = k.f(1e-6);
            let denom_r = k.max(tyf, denom_r, eps6);
            let tyf = k.t_f32;
            let rad_f = k.f(radius);
            let reach_num = k.f_bin(OP_F_MUL, tyf, rad_f, hf);
            let reach = k.f_bin(OP_F_DIV, tyf, reach_num, denom_r);
            let tyf = k.t_f32;
            let f128 = k.f(128.0);
            let reach = k.min(tyf, reach, f128);
            let tyb = k.t_bool;
            let one5 = k.f(1.5);
            let near_enough = k.cmp(OP_F_ORD_GREATER_THAN_EQUAL, tyb, reach, one5);
            let four_hundred = k.f(400.0);
            let far_enough = k.cmp(OP_F_ORD_LESS_THAN, tyb, cz, four_hundred);
            let a_ok = k.select(k.t_f32, near_enough, one, none);
            let b_ok = k.select(k.t_f32, far_enough, one, none);
            let both_ok = k.f_bin(OP_F_MUL, k.t_f32, a_ok, b_ok);
            let taps_count = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, both_ok, half);
            let last_w = k.f_bin(OP_F_SUB, k.t_f32, wf, one);
            let last_h = k.f_bin(OP_F_SUB, k.t_f32, hf, one);
            let tyf = k.t_f32;
            let bias_f = k.f(0.004);
            let bias = k.f_bin(OP_F_MUL, tyf, cz, bias_f);
            let rr = k.f(radius * radius);
            let mut ao_sum = none;
            for (ox, oy) in AO_OFFSETS {
                let tyf = k.t_f32;
                let ox_f = k.f(ox);
                let offx = k.f_bin(OP_F_ADD, tyf, ox_f, sway);
                let oy_f = k.f(oy);
                let offy = k.f_bin(OP_F_ADD, tyf, oy_f, sway);
                let txm = k.f_bin(OP_F_MUL, tyf, offx, reach);
                let tx = k.f_bin(OP_F_ADD, tyf, right, txm);
                let tym = k.f_bin(OP_F_MUL, tyf, offy, reach);
                let ty = k.f_bin(OP_F_ADD, tyf, down, tym);
                let tx = k.glsl(k.t_f32, GLSL_FCLAMP, &[tx, none, last_w]);
                let ty = k.glsl(k.t_f32, GLSL_FCLAMP, &[ty, none, last_h]);
                let qx = k.b.op_res(OP_CONVERT_F_TO_U, k.t_u32, &[tx]);
                let qy = k.b.op_res(OP_CONVERT_F_TO_U, k.t_u32, &[ty]);
                let tap = seen(&mut k, qx, qy, width, height, width, height, with_depth);
                let v = k.f_bin(OP_F_SUB, k.t_v3f, tap, c_point);
                let vv = k.dot(v, v);
                let tyf = k.t_f32;
                let vdot = k.dot(v, nrm);
                let over = k.f_bin(OP_F_SUB, tyf, vdot, bias);
                let tyf = k.t_f32;
                let five_m = k.f(0.005);
                let over = k.f_bin(OP_F_SUB, tyf, over, five_m);
                let over_pos = k.max(k.t_f32, over, none);
                let tyf = k.t_f32;
                let eps6 = k.f(1e-6);
                let vv_eps = k.f_bin(OP_F_ADD, tyf, vv, eps6);
                let inv = k.glsl(tyf, GLSL_INVERSE_SQRT, &[vv_eps]);
                let tyf = k.t_f32;
                let vv_rr = k.f_bin(OP_F_DIV, tyf, vv, rr);
                let fall0 = k.f_bin(OP_F_SUB, tyf, one, vv_rr);
                let fall = k.glsl(k.t_f32, GLSL_FCLAMP, &[fall0, none, one]);
                let contrib = k.f_bin(OP_F_MUL, k.t_f32, over_pos, inv);
                let contrib = k.f_bin(OP_F_MUL, k.t_f32, contrib, fall);
                ao_sum = k.f_bin(OP_F_ADD, k.t_f32, ao_sum, contrib);
            }
            let tyf = k.t_f32;
            let two_f = k.f(2.0 * strength);
            let prod = k.f_bin(OP_F_MUL, tyf, two_f, ao_sum);
            let twelve_f = k.f(12.0);
            let pulled = k.f_bin(OP_F_DIV, tyf, prod, twelve_f);
            let open0 = k.f_bin(OP_F_SUB, k.t_f32, one, pulled);
            let open_sat = k.glsl(k.t_f32, GLSL_FCLAMP, &[open0, none, one]);
            let tyf = k.t_f32;
            let f055 = k.f(0.55);
            let open_fl = k.max(tyf, open_sat, f055);
            Some(k.select(k.t_f32, taps_count, open_fl, one))
        } else {
            None
        };
        (Some(cz), Some(nrm), open)
    } else {
        (None, None, None)
    };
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
        // With depth: those at its own depth first — the share over the relative depth's
        // distance (the reference's weight); off, over the constant hundredth, as always.
        // S4 Leonida weight: share over relative depth distance. Without a
        // depth view every z is the far plane and the centre z falls back to
        // it, so the weight is share/0.02 exactly as before.
        let weight = {
            let cz = centre_z.unwrap_or_else(|| k.f(1000.0));
            let pt = seen(&mut k, qx, qy, width, height, PX, PY, with_depth);
            let zq = k.part(k.t_f32, pt, 2);
            let dz = k.f_bin(OP_F_SUB, k.t_f32, zq, cz);
            let adz = absf(&mut k, dz);
            let tyf = k.t_f32;
            let eps6 = k.f(1e-6);
            let cz_safe = k.max(tyf, cz, eps6);
            let rel = k.f_bin(OP_F_DIV, k.t_f32, adz, cz_safe);
            let denom_w = k.f_bin(OP_F_ADD, k.t_f32, hundredth, rel);
            k.f_bin(OP_F_DIV, k.t_f32, share, denom_w)
        };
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
    let tyf = k.t_f32;
    let sr_w = k.part(tyf, sr, 3);
    let sg_w = k.part(tyf, sg, 3);
    let sb_w = k.part(tyf, sb, 3);
    let ty3 = k.t_v3f;
    let all = k.construct(ty3, &[sr_w, sg_w, sb_w]);
    let sum = k.splat(sum);
    let all = k.f_bin(OP_F_DIV, k.t_v3f, all, sum);
    // The surface's own direction: with depth, the real normal; off, the face toward the eye
    // (every point as far as the next) — the light of what lies ahead of it counts, the light
    // of what lies behind it does not, either way.
    let towards = if with_depth {
        let n = normal.unwrap();
        let sr3 = k.xyz(sr);
        let dr = k.dot(sr3, n);
        let sg3 = k.xyz(sg);
        let dg = k.dot(sg3, n);
        let sb3 = k.xyz(sb);
        let db = k.dot(sb3, n);
        let dir = k.construct(k.t_v3f, &[dr, dg, db]);
        let more = k.f(1.2);
        let scaled_dir = k.scaled(dir, more);
        k.f_bin(OP_F_DIV, k.t_v3f, scaled_dir, sum)
    } else {
        let sr_z = k.part(k.t_f32, sr, 2);
        let sg_z = k.part(k.t_f32, sg, 2);
        let sb_z = k.part(k.t_f32, sb, 2);
        let face = k.construct(k.t_v3f, &[sr_z, sg_z, sb_z]);
        let more = k.f(1.2);
        let face = k.scaled(face, more);
        let face = k.b.op_res(OP_F_NEGATE, k.t_v3f, &[face]);
        k.f_bin(OP_F_DIV, k.t_v3f, face, sum)
    };
    let found = k.f_bin(OP_F_ADD, k.t_v3f, all, towards);
    // Not far from the light about, colour for colour.
    let fifth = k.f(0.2);
    let two_half = k.f(2.5);
    let low = k.scaled(all, fifth);
    let high = k.scaled(all, two_half);
    let found = k.glsl(k.t_v3f, GLSL_FCLAMP, &[found, low, high]);
    // The room's light held into the estimate (a fifth of it, or the v2 hold), and the level asked for.
    let cells = k.arg_u64(11);
    let last = k.c(CELLS);
    let room_at = k.offset(cells, last, 16);
    let kept = k.load_v4f(room_at);
    // Until the light around was measured once, the light stays as the title keeps it.
    let merge = never_measured(&mut k, kept);
    k.leave();
    k.label(merge);
    let room = k.xyz(kept);
    // The room as the floor below reads it: no number or infinity is no light, and never under 0.
    // Off, the raw room a name for itself (no instruction emitted).
    let room_clean = if no_ray {
        let zero3 = k.splat(none);
        let room_pos = k.glsl(k.t_v3f, GLSL_FMAX, &[room, zero3]);
        let ty3 = k.t_v3f;
        let wild_room = k.wild(room);
        k.select(ty3, wild_room, zero3, room_pos)
    } else {
        room
    };
    // S4: no 0.2 blend toward the room mean (sky-mean bleed); the no-ray
    // hold toward the capped room light above stays as the reference has it.
    // Leonida parity (S4): unconditional lerp toward the room mean (the
    // reference raise), then level/open below as before. room_clean is the
    // sanitised mean on the no-ray path and the raw kept mean else.
    let fifth_mix = k.f(0.2);
    let found = k.mix(found, room_clean, fifth_mix);
    let level = k.arg_f32(15);
    let found = k.scaled(found, level);
    // Shaded in its creases, where depth was had (the reference's `* level * open`).
    let found = if let Some(open_id) = open { k.scaled(found, open_id) } else { found };
    // A colour that holds no number or an infinity is no light.
    let wild = k.wild(found);
    let black = k.splat(none);
    let found = k.glsl(k.t_v3f, GLSL_FMAX, &[found, black]);
    let found = k.select(k.t_v3f, wild, black, found);
    // The dark-scene floor (v2, no-ray only): never under the adaptive floor times the global
    // room mean's tint (`room_clean`: the slow mean at `CELLS`, not this texel's dark cell or
    // estimate), shaded by `open` where depth was had, however dark the estimate fell. The
    // reference also holds `points[POINTS_READY].w` of a turn hold under it; the gather here
    // writes no such word, so that term is not held.
    let found = if floor > 0.0 {
        let room_luma = k.luma(room_clean);
        let tyb = k.t_bool;
        let thr = k.f(1e-4);
        let over_thr = k.cmp(OP_F_ORD_GREATER_THAN, tyb, room_luma, thr);
        let tyf = k.t_f32;
        let thr = k.f(1e-4);
        let denom = k.max(tyf, room_luma, thr);
        let ty3 = k.t_v3f;
        let denom3 = k.splat(denom);
        let chroma_raw = k.f_bin(OP_F_DIV, ty3, room_clean, denom3);
        let ty3 = k.t_v3f;
        let lo = k.f(0.65);
        let lo3 = k.splat(lo);
        let hi = k.f(1.45);
        let hi3 = k.splat(hi);
        let chroma = k.glsl(ty3, GLSL_FCLAMP, &[chroma_raw, lo3, hi3]);
        let ty3 = k.t_v3f;
        let cf1 = k.f(1.0);
        let cf2 = k.f(0.96);
        let cf3 = k.f(0.92);
        let base = k.construct(ty3, &[cf1, cf2, cf3]);
        let tint_f = k.f(0.35);
        let tinted = k.mix(base, chroma, tint_f);
        let ty3 = k.t_v3f;
        let tint = k.select(ty3, over_thr, tinted, base);
        let tyf = k.t_f32;
        let quarter_f = k.f(0.25);
        let quarter = k.f_bin(OP_F_MUL, tyf, room_luma, quarter_f);
        let tyf = k.t_f32;
        let floor_f = k.f(floor);
        let cent_f = k.f(0.01);
        let least_floor = k.min(tyf, floor_f, cent_f);
        let tyf = k.t_f32;
        let raised = k.max(tyf, least_floor, quarter);
        let tyf = k.t_f32;
        let floor_f = k.f(floor);
        let adaptive = k.min(tyf, floor_f, raised);
        let adaptive = if let Some(open_id) = open { k.f_bin(OP_F_MUL, tyf, adaptive, open_id) } else { adaptive };
        let floor_light = k.scaled(tint, adaptive);
        k.glsl(k.t_v3f, GLSL_FMAX, &[found, floor_light])
    } else {
        found
    };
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
    // No more than `most` times the estimate's light. Without rays (v2): colour for colour, at
    // `min(most, 1.5)` of the estimate — the leftover sky and stale tiles are channel-bright
    // where the light cannot be; `found` is never under 0 here, as it was sanitised above.
    // Leonida parity (S4): one luma-scalar cap on both paths (no per-channel
    // cap, no gain overwrite): bound ramps 1 to most over fresh seconds of
    // room age. PengVIn stores age as the 1.0 validity word (mean pass), not
    // seconds since a jump, so fresh=1.0 in those units makes
    // saturate(age/fresh)=1 when settled and bound resolves to most (the
    // reference fresh default 0 also resolves to most). Polarity checked:
    // age 1.0 in PengVIn means measured-and-settled, never freshly jumped.
    let was = {
        let tyf = k.t_f32;
        let most = k.arg_f32(16);
        let age = k.part(tyf, kept, 3);
        let fresh = k.f(1.0);
        let ratio = k.f_bin(OP_F_DIV, tyf, age, fresh);
        let zero_f = k.f(0.0);
        let one_f = k.f(1.0);
        let ratio = k.max(tyf, ratio, zero_f);
        let ratio = k.min(tyf, ratio, one_f);
        let most_minus_one = k.f_bin(OP_F_SUB, tyf, most, one_f);
        let ramp = k.f_bin(OP_F_MUL, tyf, ratio, most_minus_one);
        let bound = k.f_bin(OP_F_ADD, tyf, one_f, ramp);
        let top = k.luma(found);
        let top = k.f_bin(OP_F_MUL, tyf, top, bound);
        let tiny = k.f(1e-6);
        let top = k.max(tyf, top, tiny);
        let has = k.luma(was);
        let under = k.max(tyf, has, tiny);
        let scale = k.f_bin(OP_F_DIV, tyf, top, under);
        let over_top = k.cmp(OP_F_ORD_GREATER_THAN, k.t_bool, one, scale);
        let scale = k.select(tyf, over_top, scale, one);
        k.scaled(was, scale)
    };
    // Near surfaces (every one here, as far as the pass can tell) take the larger of the two, or
    // only what was there, bounded. With the v2 stand-in on (and not bound-only), the larger of
    // the two colours is replaced by the leftover scaled whole to its gained target light
    // (`gain_combined`): its chroma kept, its light raised toward the estimate; black leftover
    // keeps the larger-of fallback above, here inside that call. Off, this is that larger-of
    // alone, instruction for instruction as it was.
    // Store (Leonida parity): bound-only keeps the capped leftover; raise
    // stores the larger of capped leftover and estimate on every path.
    let out = if bound_only {
        was
    } else {
        k.glsl(k.t_v3f, GLSL_FMAX, &[was, found])
    };
    let word = k.pack(out);
    let zero = k.c(0);
    let words = k.construct(k.t_v4u, &[word, zero, zero, zero]);
    let texel = k.texel(words);
    k.write(image, coord, texel);
    k.finish()
}

#[cfg(test)]
mod tests {
    use super::{gain_target_luma, parse_gain};

    fn luma(c: [f32; 3]) -> f32 {
        0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
    }

    /// The combiner scales by one ratio: the output's colour ratios are the leftover's, and
    /// its light is the target.
    #[test]
    fn gain_keeps_the_ratios() {
        let was = [0.2, 0.5, 0.1];
        let was_luma = luma(was);
        let target = gain_target_luma(was_luma, 0.4, 0.1, 2.0, 3.5, true).unwrap();
        let ratio = target / was_luma;
        let out = [was[0] * ratio, was[1] * ratio, was[2] * ratio];
        for (a, b) in [(0, 1), (1, 2), (0, 2)] {
            assert!((out[a] * was[b] - out[b] * was[a]).abs() < 1e-6, "ratio {a}:{b} moved");
        }
        assert!((luma(out) - target).abs() < 1e-6);
        assert!(target > was_luma && target <= 0.4 * 1.5);
    }

    /// Black (or no-number) leftover has no chroma to keep: no target, the fallback's turn.
    #[test]
    fn gain_falls_back_when_black() {
        assert_eq!(gain_target_luma(0.0, 0.4, 0.1, 2.0, 3.5, true), None);
        assert_eq!(gain_target_luma(1e-5, 0.4, 0.1, 2.0, 3.5, true), None);
        assert_eq!(gain_target_luma(1e-4, 0.4, 0.1, 2.0, 3.5, true), None);
        assert_eq!(gain_target_luma(f32::NAN, 0.4, 0.1, 2.0, 3.5, true), None);
        assert!(gain_target_luma(2e-4, 0.4, 0.1, 2.0, 3.5, true).is_some());
    }

    /// The target never passes the most cap (`found * most`, without rays `min(most, 1.5)`),
    /// and never drops under the estimate however hard the knee compresses.
    #[test]
    fn gain_is_clamped_by_most_and_found() {
        let target = gain_target_luma(1.0, 1.0, 0.0, 2.0, 8.0, false).unwrap();
        assert!(target <= 2.0 && (target - 1.6).abs() < 1e-6, "target {target}");
        let target = gain_target_luma(1.0, 1.0, 0.0, 4.0, 8.0, true).unwrap();
        assert!(target <= 1.5 && (target - 8.0 * 1.5 / 9.5).abs() < 1e-6, "target {target}");
        let target = gain_target_luma(0.01, 1.0, 0.1, 2.0, 3.5, false).unwrap();
        assert_eq!(target, 1.0);
    }

    /// `PENGVIN_AMBIENT_GAIN`: default `1.0` (measured calibration, FixB Step 4), finite values clamped to `1.0..=8.0`.
    #[test]
    fn gain_parses() {
        assert_eq!(parse_gain(None), 1.0);
        assert_eq!(parse_gain(Some("2.5")), 2.5);
        assert_eq!(parse_gain(Some(" 4 ")), 4.0);
        assert_eq!(parse_gain(Some("0.5")), 1.0);
        assert_eq!(parse_gain(Some("100")), 8.0);
        assert_eq!(parse_gain(Some("junk")), 1.0);
        assert_eq!(parse_gain(Some("inf")), 1.0);
        assert_eq!(parse_gain(Some("NaN")), 1.0);
        assert_eq!(parse_gain(Some("")), 1.0);
    }
}
