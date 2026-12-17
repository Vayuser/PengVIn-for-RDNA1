//! Completes the console's rectangle lists (topology 17) on a card with no such primitive: each rectangle arrives as one triangle and leaves as two; the fourth vertex is `a + b - corner`.
//! Outputs the pixel stage reads flat or as bits (`copy_locations`) are never computed: every emitted vertex gets vertex 0's value (shortcut: follows from the triangle provoking-vertex setting, not measured on a rectangle).
//! The algorithm is larp's `crates/larp-shader/src/emit/rect.rs` (GPL-3.0-or-later); the no-corner fourth vertex and primitive id follow Vesuvite's `rect_list.rs` (UMCEKO/vesuvite at 08f1e73).

use std::collections::{HashMap, HashSet};

use super::builder::SpirvBuilder;
use super::ops::*;

const VERTICES: u32 = 6;

const MAX_SCALARS: u32 = 1024;

const MAX_DISTANCES: u32 = 8;

const DECO_RELAXED_PRECISION: u32 = 0;
const DECO_INVARIANT: u32 = 18;

const INPUT_DECOS: [u32; 6] = [
    DECO_RELAXED_PRECISION,
    DEC_NO_PERSPECTIVE,
    DEC_FLAT,
    DEC_CENTROID,
    DEC_SAMPLE,
    DEC_COMPONENT,
];

const OUTPUT_DECOS: [u32; 7] = [
    DECO_RELAXED_PRECISION,
    DECO_INVARIANT,
    DEC_NO_PERSPECTIVE,
    DEC_FLAT,
    DEC_CENTROID,
    DEC_SAMPLE,
    DEC_COMPONENT,
];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RectGsError {
    #[error("rectangle list: the stage is not well-formed SPIR-V: {0}")]
    Malformed(&'static str),
    #[error("rectangle list: the vertex stage writes no Position")]
    NoPosition,
    #[error("rectangle list: {0}")]
    Unsupported(&'static str),
    #[error("rectangle list: {scalars} output scalars over six vertices, more than 1024")]
    TooManyOutputs { scalars: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Position,
    Location(u32, bool),
    Clip(u32),
    Cull(u32),
}

#[derive(Debug, Clone)]
struct Out {
    kind: Kind,
    decos: Vec<Vec<u32>>,
}

#[derive(Default)]
struct Types {
    floats: HashMap<u32, u32>,
    vectors: HashMap<u32, (u32, u32)>,
    arrays: HashMap<u32, (u32, u32)>,
    consts: HashMap<u32, u32>,
}

impl Types {
    fn vec4_width(&self, ty: u32) -> Option<u32> {
        let &(elem, count) = self.vectors.get(&ty)?;
        let width = *self.floats.get(&elem)?;
        (count == 4).then_some(width)
    }

    fn f32_array_len(&self, ty: u32) -> Option<u32> {
        let &(elem, len_id) = self.arrays.get(&ty)?;
        (self.floats.get(&elem) == Some(&32))
            .then(|| self.consts.get(&len_id).copied())
            .flatten()
    }
}

fn scan(vs: &[u32]) -> Result<Vec<Out>, RectGsError> {
    let bad = RectGsError::Malformed;
    if vs.len() < 5 || vs[0] != SPIRV_MAGIC {
        return Err(bad("no SPIR-V header"));
    }
    let mut types = Types::default();
    let mut decorations: HashMap<u32, Vec<Vec<u32>>> = HashMap::new();
    let mut pointers: HashMap<u32, u32> = HashMap::new();
    let mut variables: Vec<(u32, u32)> = Vec::new();
    let mut at = 5;
    while at < vs.len() {
        let words = (vs[at] >> 16) as usize;
        let op = vs[at] & 0xFFFF;
        if words == 0 || at + words > vs.len() {
            return Err(bad("an instruction runs past the end"));
        }
        let w = &vs[at..at + words];
        let short = |min: usize| {
            if words < min {
                Err(bad("an instruction is too short"))
            } else {
                Ok(())
            }
        };
        match op {
            OP_DECORATE => {
                short(3)?;
                decorations.entry(w[1]).or_default().push(w[2..].to_vec());
            }
            OP_TYPE_FLOAT => {
                short(3)?;
                types.floats.insert(w[1], w[2]);
            }
            OP_TYPE_VECTOR => {
                short(4)?;
                types.vectors.insert(w[1], (w[2], w[3]));
            }
            OP_TYPE_ARRAY => {
                short(4)?;
                types.arrays.insert(w[1], (w[2], w[3]));
            }
            OP_CONSTANT => {
                short(4)?;
                if words == 4 {
                    types.consts.insert(w[2], w[3]);
                }
            }
            OP_TYPE_POINTER => {
                short(4)?;
                pointers.insert(w[1], w[3]);
            }
            OP_VARIABLE => {
                short(4)?;
                if w[3] == SC_OUTPUT {
                    variables.push((w[1], w[2]));
                }
            }
            _ => {}
        }
        at += words;
    }

    let mut outs: Vec<Out> = Vec::new();
    for (ptr_ty, id) in variables {
        let Some(&pointee) = pointers.get(&ptr_ty) else {
            return Err(bad("an output of no pointer type"));
        };
        let decos = decorations.remove(&id).unwrap_or_default();
        let operand = |dec: u32| {
            decos
                .iter()
                .find(|d| d[0] == dec)
                .map(|d| d.get(1).copied())
        };
        let kind = match (operand(DEC_BUILTIN), operand(DEC_LOCATION)) {
            (Some(Some(BUILTIN_POSITION)), None) => {
                if types.vec4_width(pointee) != Some(32) {
                    return Err(RectGsError::Unsupported(
                        "a Position that is not a vec4 of f32",
                    ));
                }
                Kind::Position
            }
            (Some(Some(builtin @ (BUILTIN_CLIP_DISTANCE | BUILTIN_CULL_DISTANCE))), None) => {
                let len = match types.f32_array_len(pointee) {
                    Some(len @ 1..=MAX_DISTANCES) => len,
                    _ => {
                        return Err(RectGsError::Unsupported(
                            "a ClipDistance or CullDistance that is not an array of 1 to 8 f32",
                        ));
                    }
                };
                if builtin == BUILTIN_CLIP_DISTANCE {
                    Kind::Clip(len)
                } else {
                    Kind::Cull(len)
                }
            }
            (Some(_), _) => {
                return Err(RectGsError::Unsupported(
                    "a built-in output other than Position, ClipDistance and CullDistance",
                ));
            }
            (None, Some(Some(location))) => match types.vec4_width(pointee) {
                Some(32) => Kind::Location(location, false),
                Some(16) => Kind::Location(location, true),
                _ => {
                    return Err(RectGsError::Unsupported(
                        "a Location output that is not a vec4 of f32 or f16",
                    ));
                }
            },
            (None, Some(None)) => return Err(bad("a Location without a number")),
            (None, None) => {
                return Err(RectGsError::Unsupported(
                    "an output with neither a Location nor a built-in",
                ));
            }
        };
        outs.push(Out { kind, decos });
    }

    let mut scalars = 0u32;
    for (i, o) in outs.iter().enumerate() {
        if outs[..i].iter().any(|p| match (p.kind, o.kind) {
            (Kind::Location(a, _), Kind::Location(b, _)) => a == b,
            (Kind::Position, Kind::Position)
            | (Kind::Clip(_), Kind::Clip(_))
            | (Kind::Cull(_), Kind::Cull(_)) => true,
            _ => false,
        }) {
            return Err(RectGsError::Unsupported(
                "two outputs at one Location or one built-in",
            ));
        }
        scalars = scalars.saturating_add(match o.kind {
            Kind::Position | Kind::Location(..) => 4,
            Kind::Clip(n) | Kind::Cull(n) => n,
        });
    }
    if !outs.iter().any(|o| o.kind == Kind::Position) {
        return Err(RectGsError::NoPosition);
    }
    if scalars.saturating_mul(VERTICES) > MAX_SCALARS {
        return Err(RectGsError::TooManyOutputs { scalars });
    }
    Ok(outs)
}

struct Chan {
    input: u32,
    output: u32,
    element: Option<u32>,
    ty: u32,
    in_ptr: u32,
    out_ptr: u32,
    copy: bool,
}

fn eq(b: &mut SpirvBuilder, bool_ty: u32, p: u32, q: u32) -> u32 {
    b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[p, q])
}

fn and(b: &mut SpirvBuilder, bool_ty: u32, p: u32, q: u32) -> u32 {
    b.emit_res(OP_LOGICAL_AND, bool_ty, &[p, q])
}

fn or(b: &mut SpirvBuilder, bool_ty: u32, p: u32, q: u32) -> u32 {
    b.emit_res(OP_LOGICAL_OR, bool_ty, &[p, q])
}

fn not(b: &mut SpirvBuilder, bool_ty: u32, p: u32) -> u32 {
    b.emit_res(OP_LOGICAL_NOT, bool_ty, &[p])
}

fn opposite(b: &mut SpirvBuilder, ty: u32, a: u32, c: u32, at: u32) -> u32 {
    let sum = b.emit_res(OP_F_ADD, ty, &[a, c]);
    b.emit_res(OP_F_SUB, ty, &[sum, at])
}

pub fn rect_list_gs(vs_words: &[u32], copy_locations: &[u32]) -> Result<Vec<u32>, RectGsError> {
    let outs = scan(vs_words)?;

    let mut b = SpirvBuilder::new(EXEC_MODEL_GEOMETRY, "main");
    b.add_capability(CAP_GEOMETRY);
    b.add_execution_mode(EXEC_MODE_TRIANGLES, &[]);
    b.add_execution_mode(EXEC_MODE_OUTPUT_TRIANGLE_STRIP, &[]);
    b.add_execution_mode(EXEC_MODE_OUTPUT_VERTICES, &[VERTICES]);
    b.add_execution_mode(EXEC_MODE_INVOCATIONS, &[1]);
    let entry = b.alloc_id();
    b.enter_entry_block(entry);

    let f32_ty = b.ty_f32();
    let bool_ty = b.ty_bool();
    let at_vertex = [b.const_u32(0), b.const_u32(1), b.const_u32(2)];

    let mut chans: Vec<Chan> = Vec::new();
    let mut position = 0;
    for o in &outs {
        let (input, output) = match o.kind {
            Kind::Position | Kind::Location(..) => {
                let ty = match o.kind {
                    Kind::Location(_, true) => {
                        b.add_capability(CAP_STORAGE_INPUT_OUTPUT_16);
                        let half = b.ty_f16();
                        b.ty_vec(half, 4)
                    }
                    _ => b.ty_vec4_f32(),
                };
                let arr_ty = b.ty_array(ty, 3);
                let in_var_ty = b.ty_ptr(SC_INPUT, arr_ty);
                let out_ptr = b.ty_ptr(SC_OUTPUT, ty);
                let in_ptr = b.ty_ptr(SC_INPUT, ty);
                let input = b.global_var(in_var_ty, SC_INPUT);
                let output = b.global_var(out_ptr, SC_OUTPUT);
                if o.kind == Kind::Position {
                    position = chans.len();
                }
                let copy = matches!(o.kind, Kind::Location(l, _) if copy_locations.contains(&l));
                chans.push(Chan {
                    input,
                    output,
                    element: None,
                    ty,
                    in_ptr,
                    out_ptr,
                    copy,
                });
                (input, output)
            }
            Kind::Clip(n) | Kind::Cull(n) => {
                b.add_capability(if matches!(o.kind, Kind::Clip(_)) {
                    CAP_CLIP_DISTANCE
                } else {
                    CAP_CULL_DISTANCE
                });
                let one_ty = b.ty_array(f32_ty, n);
                let arr_ty = b.ty_array(one_ty, 3);
                let in_var_ty = b.ty_ptr(SC_INPUT, arr_ty);
                let out_var_ty = b.ty_ptr(SC_OUTPUT, one_ty);
                let in_ptr = b.ty_ptr(SC_INPUT, f32_ty);
                let out_ptr = b.ty_ptr(SC_OUTPUT, f32_ty);
                let input = b.global_var(in_var_ty, SC_INPUT);
                let output = b.global_var(out_var_ty, SC_OUTPUT);
                for k in 0..n {
                    chans.push(Chan {
                        input,
                        output,
                        element: Some(k),
                        ty: f32_ty,
                        in_ptr,
                        out_ptr,
                        copy: false,
                    });
                }
                (input, output)
            }
        };
        for var in [input, output] {
            match o.kind {
                Kind::Position => b.decorate(var, DEC_BUILTIN, &[BUILTIN_POSITION]),
                Kind::Location(l, _) => b.decorate(var, DEC_LOCATION, &[l]),
                Kind::Clip(_) => b.decorate(var, DEC_BUILTIN, &[BUILTIN_CLIP_DISTANCE]),
                Kind::Cull(_) => b.decorate(var, DEC_BUILTIN, &[BUILTIN_CULL_DISTANCE]),
            }
            b.add_interface_var(var);
        }
        for d in &o.decos {
            if INPUT_DECOS.contains(&d[0]) {
                b.decorate(input, d[0], &d[1..]);
            }
            if OUTPUT_DECOS.contains(&d[0]) {
                b.decorate(output, d[0], &d[1..]);
            }
        }
    }

    let u32_ty = b.ty_u32();
    let id_in_ty = b.ty_ptr(SC_INPUT, u32_ty);
    let id_out_ty = b.ty_ptr(SC_OUTPUT, u32_ty);
    let id_in = b.global_var(id_in_ty, SC_INPUT);
    let id_out = b.global_var(id_out_ty, SC_OUTPUT);
    for var in [id_in, id_out] {
        b.decorate(var, DEC_BUILTIN, &[BUILTIN_PRIMITIVE_ID]);
        b.add_interface_var(var);
    }

    let mut have: Vec<[u32; 3]> = Vec::with_capacity(chans.len());
    for ch in &chans {
        let mut v = [0u32; 3];
        let read = if ch.copy { 1 } else { 3 };
        for vertex in 0..read {
            let ptr = match ch.element {
                None => b.access_chain(ch.in_ptr, ch.input, &[at_vertex[vertex]]),
                Some(k) => {
                    let k = b.const_u32(k);
                    b.access_chain(ch.in_ptr, ch.input, &[at_vertex[vertex], k])
                }
            };
            v[vertex] = b.load(ch.ty, ptr);
        }
        have.push(v);
    }

    let primitive = b.load(u32_ty, id_in);

    let pos = have[position];
    let mut x = [0u32; 3];
    let mut y = [0u32; 3];
    let mut w = [0u32; 3];
    for v in 0..3 {
        x[v] = b.composite_extract(f32_ty, pos[v], 0);
        y[v] = b.composite_extract(f32_ty, pos[v], 1);
        w[v] = b.composite_extract(f32_ty, pos[v], 3);
    }
    let zero = b.const_f32(0.0);
    let mut plain = b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[w[0], zero]);
    for other in [w[1], w[2]] {
        let same_w = eq(&mut b, bool_ty, other, w[0]);
        plain = and(&mut b, bool_ty, plain, same_w);
    }
    for (i, j) in [(0, 1), (0, 2), (1, 2)] {
        let same_x = eq(&mut b, bool_ty, x[i], x[j]);
        let same_y = eq(&mut b, bool_ty, y[i], y[j]);
        let together = and(&mut b, bool_ty, same_x, same_y);
        let apart = not(&mut b, bool_ty, together);
        plain = and(&mut b, bool_ty, plain, apart);
    }

    let mut corner = [0u32; 3];
    for i in 0..3 {
        let (a, c) = ((i + 1) % 3, (i + 2) % 3);
        let xa = eq(&mut b, bool_ty, x[i], x[a]);
        let yc = eq(&mut b, bool_ty, y[i], y[c]);
        let xc = eq(&mut b, bool_ty, x[i], x[c]);
        let ya = eq(&mut b, bool_ty, y[i], y[a]);
        let one = and(&mut b, bool_ty, xa, yc);
        let other = and(&mut b, bool_ty, xc, ya);
        let shares = or(&mut b, bool_ty, one, other);
        let mut here = and(&mut b, bool_ty, shares, plain);
        for &earlier_corner in &corner[..i] {
            let earlier = not(&mut b, bool_ty, earlier_corner);
            here = and(&mut b, bool_ty, here, earlier);
        }
        corner[i] = here;
    }
    let first_or_third = or(&mut b, bool_ty, corner[0], corner[2]);

    let mut emitted: Vec<[u32; 6]> = Vec::with_capacity(chans.len());
    for (ch, v) in chans.iter().zip(&have) {
        let [p0, p1, p2] = *v;
        if ch.copy {
            emitted.push([p0; 6]);
            continue;
        }
        let ty = ch.ty;
        let f0 = opposite(&mut b, ty, p1, p2, p0);
        let f1 = opposite(&mut b, ty, p2, p0, p1);
        let f2 = opposite(&mut b, ty, p0, p1, p2);
        let middle = b.select(ty, corner[1], f1, p0);
        let late = b.select(ty, corner[2], f2, middle);
        let p3 = b.select(ty, corner[0], f0, late);
        let third_x = b.select(ty, corner[0], p3, p2);
        let fifth = b.select(ty, first_or_third, p3, p2);
        let tail = b.select(ty, corner[2], p1, p3);
        let sixth = b.select(ty, corner[0], p2, tail);
        emitted.push([p0, p1, third_x, p0, fifth, sixth]);
    }

    for vertex in 0..VERTICES as usize {
        for (ch, values) in chans.iter().zip(&emitted) {
            let ptr = match ch.element {
                None => ch.output,
                Some(k) => {
                    let k = b.const_u32(k);
                    b.access_chain(ch.out_ptr, ch.output, &[k])
                }
            };
            b.store(ptr, values[vertex]);
        }
        b.store(id_out, primitive);
        b.emit(OP_EMIT_VERTEX, &[]);
        if vertex % 3 == 2 {
            b.emit(OP_END_PRIMITIVE, &[]);
        }
    }
    b.ret();
    Ok(b.finish(entry))
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PixelReads {
    pub copy: Vec<u32>,
    pub per_vertex: bool,
    pub per_primitive: bool,
}

pub fn pixel_reads(ps_words: &[u32]) -> Result<PixelReads, RectGsError> {
    let bad = RectGsError::Malformed;
    if ps_words.len() < 5 || ps_words[0] != SPIRV_MAGIC {
        return Err(bad("no SPIR-V header"));
    }
    let mut inputs: HashSet<u32> = HashSet::new();
    let mut decorations: Vec<(u32, u32, Option<u32>)> = Vec::new();
    let mut at = 5;
    while at < ps_words.len() {
        let words = (ps_words[at] >> 16) as usize;
        let op = ps_words[at] & 0xFFFF;
        if words == 0 || at + words > ps_words.len() {
            return Err(bad("an instruction runs past the end"));
        }
        let w = &ps_words[at..at + words];
        match op {
            OP_DECORATE => {
                if words < 3 {
                    return Err(bad("an instruction is too short"));
                }
                decorations.push((w[1], w[2], w.get(3).copied()));
            }
            OP_VARIABLE => {
                if words < 4 {
                    return Err(bad("an instruction is too short"));
                }
                if w[3] == SC_INPUT {
                    inputs.insert(w[2]);
                }
            }
            _ => {}
        }
        at += words;
    }

    let location: HashMap<u32, u32> = decorations
        .iter()
        .filter(|&&(_, dec, _)| dec == DEC_LOCATION)
        .filter_map(|&(target, _, operand)| Some((target, operand?)))
        .collect();
    let mut reads = PixelReads::default();
    for &(target, dec, _) in &decorations {
        if !inputs.contains(&target) {
            continue;
        }
        match dec {
            DEC_FLAT => reads.copy.extend(location.get(&target)),
            DEC_PER_VERTEX_KHR => reads.per_vertex = true,
            DEC_PER_PRIMITIVE_EXT => reads.per_primitive = true,
            _ => {}
        }
    }
    reads.copy.sort_unstable();
    reads.copy.dedup();
    Ok(reads)
}

#[cfg(test)]
mod tests {
    use super::super::builder::encode_string;
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn spirv_val(words: &[u32]) {
        let Ok(mut child) = Command::new("spirv-val")
            .arg("--target-env")
            .arg("vulkan1.3")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return;
        };
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "spirv-val failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn vertex_stage(locations: &[(u32, bool)], clip: u32, cull: u32, position: bool) -> Vec<u32> {
        let mut b = SpirvBuilder::new(EXEC_MODEL_VERTEX, "main");
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let declare = |b: &mut SpirvBuilder, ty: u32| {
            let ptr_ty = b.ty_ptr(SC_OUTPUT, ty);
            let var = b.global_var(ptr_ty, SC_OUTPUT);
            b.add_interface_var(var);
            let zero = b.const_null(ty);
            b.store(var, zero);
            var
        };
        if position {
            let v4 = b.ty_vec4_f32();
            let var = declare(&mut b, v4);
            b.decorate(var, DEC_BUILTIN, &[BUILTIN_POSITION]);
        }
        for &(location, half) in locations {
            let ty = if half {
                b.add_capability(CAP_STORAGE_INPUT_OUTPUT_16);
                let h = b.ty_f16();
                b.ty_vec(h, 4)
            } else {
                b.ty_vec4_f32()
            };
            let var = declare(&mut b, ty);
            b.decorate(var, DEC_LOCATION, &[location]);
        }
        for (len, cap, builtin) in [
            (clip, CAP_CLIP_DISTANCE, BUILTIN_CLIP_DISTANCE),
            (cull, CAP_CULL_DISTANCE, BUILTIN_CULL_DISTANCE),
        ] {
            if len > 0 {
                b.add_capability(cap);
                let f = b.ty_f32();
                let arr = b.ty_array(f, len);
                let var = declare(&mut b, arr);
                b.decorate(var, DEC_BUILTIN, &[builtin]);
            }
        }
        b.ret();
        b.finish(entry)
    }

    fn instructions(words: &[u32]) -> Vec<&[u32]> {
        let mut out = Vec::new();
        let mut at = 5;
        while at < words.len() {
            let n = (words[at] >> 16) as usize;
            assert!(n >= 1 && at + n <= words.len(), "a malformed instruction");
            out.push(&words[at..at + n]);
            at += n;
        }
        out
    }

    fn count_op(words: &[u32], op: u32) -> usize {
        instructions(words)
            .iter()
            .filter(|w| w[0] & 0xFFFF == op)
            .count()
    }

    fn results_of(words: &[u32], op: u32) -> HashSet<u32> {
        instructions(words)
            .iter()
            .filter(|w| w[0] & 0xFFFF == op)
            .map(|w| w[2])
            .collect()
    }

    fn output_vars(words: &[u32]) -> Vec<u32> {
        instructions(words)
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_VARIABLE && w[3] == SC_OUTPUT)
            .map(|w| w[2])
            .collect()
    }

    fn output_at(words: &[u32], location: u32) -> u32 {
        let outputs = output_vars(words);
        let found: Vec<u32> = instructions(words)
            .iter()
            .filter(|w| {
                w[0] & 0xFFFF == OP_DECORATE
                    && w[2] == DEC_LOCATION
                    && w[3] == location
                    && outputs.contains(&w[1])
            })
            .map(|w| w[1])
            .collect();
        assert_eq!(found.len(), 1, "one output at Location {location}");
        found[0]
    }

    fn stored_to(words: &[u32], var: u32) -> Vec<u32> {
        instructions(words)
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_STORE && w[1] == var)
            .map(|w| w[2])
            .collect()
    }

    #[test]
    fn f32_locations_validate() {
        let vs = vertex_stage(&[(0, false), (1, false), (3, false)], 0, 0, true);
        let gs = rect_list_gs(&vs, &[]).unwrap();
        spirv_val(&gs);
    }

    #[test]
    fn an_f16_location_validates() {
        let vs = vertex_stage(&[(0, false), (2, true)], 0, 0, true);
        let gs = rect_list_gs(&vs, &[]).unwrap();
        spirv_val(&gs);
        let caps: Vec<u32> = instructions(&gs)
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_CAPABILITY)
            .map(|w| w[1])
            .collect();
        assert!(caps.contains(&CAP_FLOAT16) && caps.contains(&CAP_STORAGE_INPUT_OUTPUT_16));
    }

    #[test]
    fn clip_and_cull_distances_validate() {
        let vs = vertex_stage(&[(0, false)], 4, 2, true);
        let gs = rect_list_gs(&vs, &[]).unwrap();
        spirv_val(&gs);
        let caps: Vec<u32> = instructions(&gs)
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_CAPABILITY)
            .map(|w| w[1])
            .collect();
        assert!(caps.contains(&CAP_CLIP_DISTANCE) && caps.contains(&CAP_CULL_DISTANCE));
    }

    #[test]
    fn one_and_thirty_two_locations_validate() {
        let one = vertex_stage(&[(0, false)], 0, 0, true);
        spirv_val(&rect_list_gs(&one, &[]).unwrap());
        let locations: Vec<(u32, bool)> = (0..32).map(|l| (l, l % 5 == 4)).collect();
        let many = vertex_stage(&locations, 0, 0, true);
        spirv_val(&rect_list_gs(&many, &[]).unwrap());
    }

    #[test]
    fn a_copy_location_is_stored_from_vertex_zero() {
        let vs = vertex_stage(&[(0, false), (1, false)], 0, 0, true);
        let gs = rect_list_gs(&vs, &[1]).unwrap();
        spirv_val(&gs);
        let sums = {
            let mut s = results_of(&gs, OP_F_ADD);
            s.extend(results_of(&gs, OP_F_SUB));
            s
        };
        assert!(!sums.is_empty(), "the computed outputs add and subtract");
        let loads = results_of(&gs, OP_LOAD);
        let selects = results_of(&gs, OP_SELECT);

        let copied = stored_to(&gs, output_at(&gs, 1));
        assert_eq!(copied.len(), 6);
        assert!(
            copied
                .iter()
                .all(|v| !sums.contains(v) && loads.contains(v))
        );
        assert_eq!(copied.iter().collect::<HashSet<_>>().len(), 1);

        let computed = stored_to(&gs, output_at(&gs, 0));
        assert_eq!(computed.len(), 6);
        assert!(computed.iter().any(|v| selects.contains(v)));
    }

    #[test]
    fn the_module_is_a_six_vertex_geometry_stage_with_the_vertex_stage_s_interface() {
        let vs = vertex_stage(&[(0, false), (1, false), (3, true)], 4, 2, true);
        let outputs = 7;
        let gs = rect_list_gs(&vs, &[]).unwrap();
        spirv_val(&gs);
        assert_eq!(gs[1], SPIRV_VERSION_1_6);

        let ins = instructions(&gs);
        let caps: Vec<u32> = ins
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_CAPABILITY)
            .map(|w| w[1])
            .collect();
        assert!(caps.contains(&CAP_GEOMETRY));

        let modes: Vec<(u32, Vec<u32>)> = ins
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_EXECUTION_MODE)
            .map(|w| (w[2], w[3..].to_vec()))
            .collect();
        assert!(modes.contains(&(EXEC_MODE_OUTPUT_VERTICES, vec![6])));
        assert!(modes.contains(&(EXEC_MODE_TRIANGLES, vec![])));
        assert!(modes.contains(&(EXEC_MODE_OUTPUT_TRIANGLE_STRIP, vec![])));

        let entry_points: Vec<&&[u32]> = ins
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_ENTRY_POINT)
            .collect();
        assert_eq!(entry_points.len(), 1);
        let e = entry_points[0];
        assert_eq!(e[1], EXEC_MODEL_GEOMETRY);
        let name = encode_string("main");
        assert_eq!(&e[3..3 + name.len()], &name[..]);
        assert_eq!(e.len() - 3 - name.len(), 2 * outputs);

        assert_eq!(output_vars(&gs).len(), outputs);
        let inputs = ins
            .iter()
            .filter(|w| w[0] & 0xFFFF == OP_VARIABLE && w[3] == SC_INPUT)
            .count();
        assert_eq!(inputs, outputs);
        for l in [0, 1, 3] {
            output_at(&gs, l);
        }

        assert_eq!(count_op(&gs, OP_EMIT_VERTEX), 6);
        assert_eq!(count_op(&gs, OP_END_PRIMITIVE), 2);
    }

    fn defining(words: &[u32], id: u32) -> Option<&[u32]> {
        instructions(words)
            .into_iter()
            .find(|w| matches!(w[0] & 0xFFFF, OP_SELECT | OP_LOAD) && w.len() >= 3 && w[2] == id)
    }

    #[test]
    fn without_a_corner_the_fourth_vertex_is_vertex_zero() {
        let vs = vertex_stage(&[(0, false), (1, true)], 0, 0, true);
        let gs = rect_list_gs(&vs, &[]).unwrap();
        spirv_val(&gs);
        for location in [0, 1] {
            let stored = stored_to(&gs, output_at(&gs, location));
            assert_eq!(stored.len(), 6);
            let third = defining(&gs, stored[2]).unwrap();
            assert_eq!(third[0] & 0xFFFF, OP_SELECT);
            let mut at = third[4];
            let mut selects = 0;
            while let Some(w) = defining(&gs, at).filter(|w| w[0] & 0xFFFF == OP_SELECT) {
                at = w[5];
                selects += 1;
            }
            assert_eq!(selects, 3, "corner first, third and second, then none");
            assert_eq!(at, stored[0], "none: vertex 0's element");
            assert_eq!(defining(&gs, at).unwrap()[0] & 0xFFFF, OP_LOAD);
        }
        assert_eq!(count_op(&gs, OP_F_SUB), 9);
        assert_eq!(count_op(&gs, OP_F_ADD), 9);
    }

    #[test]
    fn the_primitive_id_is_forwarded_to_every_vertex() {
        let cases: [(&[(u32, bool)], u32, u32); 4] = [
            (&[(0, false)], 0, 0),
            (&[(0, false), (2, true)], 0, 0),
            (&[(0, false)], 4, 2),
            (&[(0, false), (1, true)], 3, 1),
        ];
        for (locations, clip, cull) in cases {
            let vs = vertex_stage(locations, clip, cull, true);
            let gs = rect_list_gs(&vs, &[]).unwrap();
            spirv_val(&gs);
            let ins = instructions(&gs);
            let variable_class = |id: u32| {
                ins.iter()
                    .find(|w| w[0] & 0xFFFF == OP_VARIABLE && w[2] == id)
                    .map(|w| w[3])
            };
            let ids: Vec<u32> = ins
                .iter()
                .filter(|w| {
                    w[0] & 0xFFFF == OP_DECORATE
                        && w[2] == DEC_BUILTIN
                        && w[3] == BUILTIN_PRIMITIVE_ID
                })
                .map(|w| w[1])
                .collect();
            assert_eq!(ids.len(), 2, "one input and one output");
            let input = *ids
                .iter()
                .find(|&&v| variable_class(v) == Some(SC_INPUT))
                .unwrap();
            let output = *ids
                .iter()
                .find(|&&v| variable_class(v) == Some(SC_OUTPUT))
                .unwrap();
            let ptr_ty = ins
                .iter()
                .find(|w| w[0] & 0xFFFF == OP_VARIABLE && w[2] == input)
                .map(|w| w[1])
                .unwrap();
            let pointee = ins
                .iter()
                .find(|w| w[0] & 0xFFFF == OP_TYPE_POINTER && w[1] == ptr_ty)
                .map(|w| w[3])
                .unwrap();
            let int = ins
                .iter()
                .find(|w| w[0] & 0xFFFF == OP_TYPE_INT && w[1] == pointee)
                .expect("a scalar integer");
            assert_eq!((int[2], int[3]), (32, 0));
            let entry = ins
                .iter()
                .find(|w| w[0] & 0xFFFF == OP_ENTRY_POINT)
                .unwrap();
            let interface = &entry[3 + encode_string("main").len()..];
            assert!(interface.contains(&input) && interface.contains(&output));
            let loads = ins
                .iter()
                .filter(|w| w[0] & 0xFFFF == OP_LOAD && w[3] == input)
                .count();
            assert_eq!(loads, 1);
            assert_eq!(stored_to(&gs, output).len(), 6);
            let mut stores_since_emit = 0;
            let mut emitted = 0;
            for w in &ins {
                match w[0] & 0xFFFF {
                    OP_STORE if w[1] == output => stores_since_emit += 1,
                    OP_EMIT_VERTEX => {
                        assert_eq!(stores_since_emit, 1, "vertex {emitted}");
                        stores_since_emit = 0;
                        emitted += 1;
                    }
                    _ => {}
                }
            }
            assert_eq!(emitted, 6);
        }
    }

    fn pixel_stage(inputs: &[(u32, &[u32])], arrayed: bool) -> Vec<u32> {
        let mut b = SpirvBuilder::new(EXEC_MODEL_FRAGMENT, "main");
        b.add_execution_mode(EXEC_MODE_ORIGIN_UPPER_LEFT, &[]);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let v4 = b.ty_vec4_f32();
        let ty = if arrayed { b.ty_array(v4, 3) } else { v4 };
        for &(location, decos) in inputs {
            let ptr_ty = b.ty_ptr(SC_INPUT, ty);
            let var = b.global_var(ptr_ty, SC_INPUT);
            b.decorate(var, DEC_LOCATION, &[location]);
            for &d in decos {
                b.decorate(var, d, &[]);
            }
            b.add_interface_var(var);
        }
        let out_ptr = b.ty_ptr(SC_OUTPUT, v4);
        let out = b.global_var(out_ptr, SC_OUTPUT);
        b.decorate(out, DEC_LOCATION, &[0]);
        b.add_interface_var(out);
        let in_ptr = b.ty_ptr(SC_INPUT, v4);
        let frag = b.global_var(in_ptr, SC_INPUT);
        b.decorate(frag, DEC_BUILTIN, &[BUILTIN_FRAG_COORD]);
        b.decorate(frag, DEC_FLAT, &[]);
        b.add_interface_var(frag);
        let zero = b.const_null(v4);
        b.store(out, zero);
        b.ret();
        b.finish(entry)
    }

    #[test]
    fn flat_inputs_at_two_locations_are_copied() {
        let ps = pixel_stage(
            &[
                (5, &[DEC_FLAT]),
                (2, &[DEC_FLAT]),
                (3, &[]),
                (7, &[DEC_NO_PERSPECTIVE]),
            ],
            false,
        );
        spirv_val(&ps);
        assert_eq!(
            pixel_reads(&ps),
            Ok(PixelReads {
                copy: vec![2, 5],
                per_vertex: false,
                per_primitive: false,
            })
        );
    }

}
