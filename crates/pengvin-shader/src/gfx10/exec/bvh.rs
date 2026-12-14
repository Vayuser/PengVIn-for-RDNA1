use super::num::f16_to_f32;
use super::{APPROX, Machine, OPAQUE, Trap, address, plain};
use crate::gfx10::{BVH_A16_HALVES, Instruction, Operand};

const MISS: u32 = u32::MAX;
const BOX16: u64 = 4;
const BOX32: u64 = 5;
const CORNERS: [[usize; 3]; 4] = [[0, 12, 24], [12, 36, 24], [24, 36, 48], [24, 48, 0]];

struct Ray {
    tmax: f32,
    origin: [f32; 3],
    dir: [f32; 3],
    inv: [f32; 3],
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn float(bytes: &[u8], at: usize) -> f32 {
    f32::from_bits(word(bytes, at))
}

fn half(bytes: &[u8], at: usize) -> f32 {
    f16_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

fn toward_zero(sum: f64, error: f64) -> f32 {
    let r = sum as f32;
    if !sum.is_finite() {
        return r;
    }
    if r.is_infinite() {
        return f32::MAX.copysign(r);
    }
    let back = f64::from(r);
    let away = back.abs() > sum.abs() || back == sum && error != 0.0 && (error < 0.0) != (sum < 0.0);
    if away && r != 0.0 { f32::from_bits(r.to_bits() - 1) } else { r }
}

fn slab(plane: f32, origin: f32, inv: f32) -> f32 {
    let (a, b) = (f64::from(plane), -f64::from(origin));
    let sum = a + b;
    let part = sum - a;
    let error = (a - (sum - part)) + (b - part);
    let from = toward_zero(sum, error);
    toward_zero(f64::from(from) * f64::from(inv), 0.0)
}

fn settled(x: f32) -> u32 {
    if x.is_nan() {
        0xFFC0_0000
    } else if x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

fn children(ray: &Ray, node: &[u8], wide: bool) -> [u32; 4] {
    let mut near = [f32::INFINITY; 4];
    let mut found = [MISS; 4];
    for i in 0..4 {
        let corner = |high: usize, c: usize| {
            if wide { float(node, 16 + 24 * i + 12 * high + 4 * c) } else { half(node, 16 + 12 * i + 6 * high + 2 * c) }
        };
        let child = word(node, 4 * i);
        if child == MISS {
            continue;
        }
        let mut enter = f32::NAN;
        let mut leave = f32::NAN;
        for c in 0..3 {
            let back = usize::from(ray.inv[c].is_sign_negative());
            enter = enter.max(slab(corner(back, c), ray.origin[c], ray.inv[c]));
            leave = leave.min(slab(corner(1 - back, c), ray.origin[c], ray.inv[c]));
        }
        if leave >= enter && leave >= 0.0 && enter.max(0.0) <= ray.tmax {
            near[i] = enter.max(0.0);
            found[i] = child;
        }
    }
    for (a, b) in [(0, 2), (1, 3), (0, 1), (2, 3), (1, 2)] {
        if (found[b] == MISS, near[b]) < (found[a] == MISS, near[a]) {
            near.swap(a, b);
            found.swap(a, b);
        }
    }
    found
}

fn triangle(ray: &Ray, corners: [[f32; 3]; 3]) -> [f32; 5] {
    let unusable = ray.tmax.is_nan()
        || ray.origin.iter().any(|c| !c.is_finite())
        || ray.dir.iter().chain(&ray.inv).any(|c| c.is_nan());
    if unusable {
        return [f32::INFINITY, 1.0, 0.0, 0.0, 0.0];
    }
    let d = ray.dir;
    let wide = d.map(f32::abs);
    let kz = if wide[0] >= wide[1] {
        if wide[0] >= wide[2] { 0 } else { 2 }
    } else if wide[1] >= wide[2] {
        1
    } else {
        2
    };
    let (kx, ky) = ((kz + 1) % 3, (kz + 2) % 3);
    let from: [[f32; 3]; 3] = std::array::from_fn(|k| std::array::from_fn(|c| corners[k][c] - ray.origin[c]));
    let x = from.map(|p| p[kx] * d[kz] - d[kx] * p[kz]);
    let y = from.map(|p| p[ky] * d[kz] - d[ky] * p[kz]);
    let u = x[2] * y[1] - y[2] * x[1];
    let v = x[0] * y[2] - y[0] * x[2];
    let w = x[1] * y[0] - y[1] * x[0];
    let det = (u + v + w) * d[kz];
    let t = u * from[0][kz] + v * from[1][kz] + w * from[2][kz];
    let back = u < 0.0 || v < 0.0 || w < 0.0;
    let front = u > 0.0 || v > 0.0 || w > 0.0;
    let turn = if d[kz] < 0.0 { -1.0 } else { 1.0 };
    let kept = |from: usize, to: usize, other: usize| {
        let (along, up) = ((x[to] - x[from]) * turn, y[to] - y[from]);
        let away = (x[other] - x[from]) * turn * up - (y[other] - y[from]) * along;
        let (out, rise) = if away < 0.0 { (up, -along) } else { (-up, along) };
        out < 0.0 || out == 0.0 && rise > 0.0
    };
    let inside = !(back && front) && (u != 0.0 || kept(1, 2, 0)) && (v != 0.0 || kept(2, 0, 1)) && (w != 0.0 || kept(0, 1, 2));
    let hit = inside && det != 0.0 && t * det >= 0.0;
    let sign = f32::from_bits(settled(det));
    [if hit { t } else { f32::INFINITY.copysign(sign) }, det, u * d[kz], v * d[kz], w * d[kz]]
}

fn a16_direction(words: &[u32]) -> [[f32; 3]; 2] {
    let half = |k: usize| {
        let (word, at) = BVH_A16_HALVES[k];
        f16_to_f32((words[word] >> at) as u16)
    };
    [[half(0), half(1), half(2)], [half(3), half(4), half(5)]]
}

impl Machine<'_> {
    pub(crate) fn intersect(&mut self, inst: &Instruction, name: &str, data: Operand, addr: &[Operand], rsrc: Operand, a16: bool) -> Result<(), Trap> {
        let (Operand::Vector { reg: d, .. }, Operand::Scalar { code: rsrc, .. }) = (data, rsrc) else {
            return self.unsupported(inst, name);
        };
        let desc = [self.get_s(rsrc), self.get_s(rsrc + 1), self.get_s(rsrc.saturating_add(2)), self.get_s(rsrc.saturating_add(3))];
        let w = desc.map(|x| x.v as u32);
        let (sorted, grow, order, leaves_first) = (w[1] >> 31 == 1, w[1] >> 23 & 0xFF, w[1] >> 21 & 3, w[1] >> 20 & 1 == 1);
        if w[3] >> 28 != 8 {
            return self.unsupported(inst, "a ray intersection whose descriptor is not a BVH");
        }
        if !sorted || grow != 0 || order != 0 || leaves_first {
            return self.unsupported(inst, "a ray intersection with unsorted children, grown boxes or another sorting order");
        }
        if w[3] >> 24 & 1 == 0 {
            return self.unsupported(inst, "a ray intersection that returns the triangle's id in place of its barycentrics");
        }
        let base = (u64::from(w[0]) | u64::from(w[1] & 0xFF) << 32) << 8;
        let nodes = u64::from(w[2]) | u64::from(w[3] & 0x3FF) << 32;
        let dt = address(desc[0].t | desc[1].t | desc[2].t | desc[3].t);
        self.pc_address = desc[1].t & super::PCREL != 0;
        let origins = [desc[0].o, desc[1].o, desc[2].o, desc[3].o, 0, 0];
        let regs: Vec<u8> = addr
            .iter()
            .flat_map(|op| match *op {
                Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg.wrapping_add(k)).collect::<Vec<u8>>(),
                _ => Vec::new(),
            })
            .collect();
        let wide_pointer = name == "image_bvh64_intersect_ray";
        let expected = usize::from(wide_pointer) + if a16 { 8 } else { 11 };
        if regs.len() != expected {
            return self.unsupported(inst, "a ray intersection with another count of operands");
        }
        let lanes = self.lanes();
        let exec = self.exec();
        for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
            let mut t = dt;
            let mut words = [0u32; 12];
            for (slot, &reg) in words.iter_mut().zip(&regs) {
                *slot = self.wave.v[usize::from(reg)][lane];
                t |= plain(self.wave.vt[usize::from(reg)][lane]);
            }
            let (pointer, rest) = if wide_pointer { (u64::from(words[0]) | u64::from(words[1]) << 32, &words[2..]) } else { (u64::from(words[0]), &words[1..]) };
            let f = |k: usize| f32::from_bits(rest[k]);
            let ray = if a16 {
                let [dir, inv] = a16_direction(&rest[4..7]);
                Ray { tmax: f(0), origin: [f(1), f(2), f(3)], dir, inv }
            } else {
                Ray { tmax: f(0), origin: [f(1), f(2), f(3)], dir: [f(4), f(5), f(6)], inv: [f(7), f(8), f(9)] }
            };
            let kind = pointer & 7;
            if pointer >> 3 > nodes {
                self.fx.ambiguous += 1;
            }
            let at = base.wrapping_add((pointer >> 3) << 6);
            let l = Some(lane as u8);
            let mut node = [0u8; 128];
            let out: [u32; 4] = match kind {
                BOX16 | BOX32 => {
                    let bytes = if kind == BOX32 { 128 } else { 64 };
                    t |= self.load(inst, at, &mut node[..bytes], l, origins)?;
                    children(&ray, &node, kind == BOX32)
                }
                0..=3 => {
                    t |= self.load(inst, at, &mut node[..64], l, origins)? | APPROX;
                    let corners = CORNERS[kind as usize].map(|from| [float(&node, from), float(&node, from + 4), float(&node, from + 8)]);
                    let [distance, det, u, v, w] = triangle(&ray, corners);
                    let id = word(&node, 60) >> (8 * kind);
                    let weight = |which: u32| [u, v, w, u][(which & 3) as usize];
                    [settled(distance), settled(det), settled(weight(id)), settled(weight(id >> 2))]
                }
                _ => {
                    t |= OPAQUE;
                    [MISS; 4]
                }
            };
            for (k, value) in out.into_iter().enumerate() {
                self.set_v(d.wrapping_add(k as u8), lane, value, t, 0);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// Six halves in order, two to a dword: `dir.x dir.y`, `dir.z inv.x`, `inv.y inv.z`.
    #[test]
    fn an_a16_rays_halves_are_direction_then_inverse_in_order() {
        let words = [0x3C00 | 0x4000 << 16, 0xB800 | 0x4400 << 16, 0x3400 | 0xC800 << 16];
        assert_eq!(super::a16_direction(&words), [[1.0, 2.0, -0.5], [4.0, 0.25, -8.0]]);
    }
}
