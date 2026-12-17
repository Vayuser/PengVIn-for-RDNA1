//! Removes, from a finished module, function instructions without side effects whose result no
//! other instruction reads. Removing what is never read changes no value the invocation computes
//! or writes.

use std::collections::{HashMap, HashSet};

use super::ops::*;

/// GLSL.std.450 instructions that write through a pointer operand.
const GLSL_MODF: u32 = 35;
const GLSL_FREXP: u32 = 51;

pub(super) fn drop_dead_code(
    words: &mut Vec<u32>,
    owners: Option<&mut Vec<super::op_tally::Key>>,
) {
    let insts = instructions(words);
    let mut sc_of_ptr_ty: HashMap<u32, u32> = HashMap::new();
    let mut ty_of: HashMap<u32, u32> = HashMap::new();
    let mut glsl = None;
    for &(at, op, len) in &insts {
        let a = &words[at + 1..at + len];
        match op {
            OP_TYPE_POINTER => {
                sc_of_ptr_ty.insert(a[0], a[1]);
            }
            OP_EXT_INST_IMPORT if &a[1..] == super::builder::encode_string("GLSL.std.450").as_slice() => glsl = Some(a[0]),
            OP_VARIABLE | OP_ACCESS_CHAIN => {
                ty_of.insert(a[1], a[0]);
            }
            _ => {}
        }
    }
    let class = |ptr: u32| ty_of.get(&ptr).and_then(|t| sc_of_ptr_ty.get(t)).copied();

    let removable = |op: u32, a: &[u32]| -> bool {
        match op {
            OP_LOAD => a.len() == 3 && matches!(class(a[2]), Some(SC_FUNCTION | SC_INPUT | SC_UNIFORM | SC_PUSH_CONSTANT)),
            OP_EXT_INST => Some(a[2]) == glsl && !matches!(a[3], GLSL_MODF | GLSL_FREXP),
            _ => PURE.contains(&op),
        }
    };
    let bound = words[3] as usize;
    let mut uses = vec![0u32; bound];
    let mut def = vec![usize::MAX; bound];
    let mut queue = Vec::new();
    // Names and decorations outside functions do not keep results alive.
    let mut inside = false;
    for (k, &(at, op, len)) in insts.iter().enumerate() {
        if op == OP_FUNCTION {
            inside = true;
        }
        if !inside {
            continue;
        }
        let a = &words[at + 1..at + len];
        inside = op != OP_FUNCTION_END;
        let pure = removable(op, a);
        if pure {
            def[a[1] as usize] = k;
            queue.push(k);
        }
        // Literals can look like uses, but only values below the bound can name a result.
        for &id in &a[if pure { 2 } else { 0 }..] {
            if let Some(count) = uses.get_mut(id as usize) {
                *count += 1;
            }
        }
    }
    let mut dead = vec![false; insts.len()];
    let mut removed = HashSet::new();
    while let Some(k) = queue.pop() {
        let (at, _, len) = insts[k];
        let a = &words[at + 1..at + len];
        if dead[k] || uses[a[1] as usize] != 0 {
            continue;
        }
        dead[k] = true;
        removed.insert(a[1]);
        for &id in &a[2..] {
            if let Some(count) = uses.get_mut(id as usize) {
                *count -= 1;
                if *count == 0 && def[id as usize] != usize::MAX {
                    queue.push(def[id as usize]);
                }
            }
        }
    }
    if removed.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(words.len());
    let mut out_owners = owners.as_ref().map(|o| Vec::with_capacity(o.len()));
    out.extend_from_slice(&words[..5]);
    for (k, &(at, op, len)) in insts.iter().enumerate() {
        let names_removed = matches!(op, OP_NAME | OP_DECORATE) && removed.contains(&words[at + 1]);
        if !dead[k] && !names_removed {
            out.extend_from_slice(&words[at..at + len]);
            if let (Some(dst), Some(src)) = (out_owners.as_mut(), owners.as_ref()) {
                dst.push(src[k]);
            }
        }
    }
    *words = out;
    if let (Some(dst), Some(src)) = (owners, out_owners) {
        *dst = src;
    }
}

/// Instructions with a result type and id and no side effect.
const PURE: &[u32] = &[
    OP_ACCESS_CHAIN, OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_VECTOR_EXTRACT_DYNAMIC, OP_SELECT, OP_BITCAST,
    OP_COPY_OBJECT, OP_PHI, OP_U_CONVERT, OP_S_CONVERT, OP_F_CONVERT, OP_CONVERT_F_TO_U, OP_CONVERT_F_TO_S,
    OP_CONVERT_S_TO_F, OP_CONVERT_U_TO_F, OP_CONVERT_U_TO_PTR, OP_I_ADD, OP_I_SUB, OP_I_MUL, OP_S_NEGATE, OP_NOT,
    OP_F_ADD, OP_F_SUB, OP_F_MUL, OP_F_DIV, OP_F_NEGATE, OP_SHIFT_RIGHT_LOGICAL, OP_SHIFT_RIGHT_ARITHMETIC,
    OP_SHIFT_LEFT_LOGICAL, OP_BITWISE_OR, OP_BITWISE_XOR, OP_BITWISE_AND, OP_BITFIELD_INSERT, OP_BITFIELD_S_EXTRACT,
    OP_BITFIELD_U_EXTRACT, OP_BIT_COUNT, OP_I_EQUAL, OP_I_NOT_EQUAL, OP_U_GREATER_THAN, OP_S_GREATER_THAN,
    OP_U_GREATER_THAN_EQUAL, OP_S_GREATER_THAN_EQUAL, OP_U_LESS_THAN, OP_S_LESS_THAN, OP_U_LESS_THAN_EQUAL,
    OP_S_LESS_THAN_EQUAL, OP_LOGICAL_EQUAL, OP_LOGICAL_NOT_EQUAL, OP_LOGICAL_OR, OP_LOGICAL_AND, OP_LOGICAL_NOT,
    OP_IS_NAN, OP_IS_INF, OP_F_ORD_EQUAL, OP_F_UNORD_EQUAL, OP_F_ORD_NOT_EQUAL, OP_F_UNORD_NOT_EQUAL,
    OP_F_ORD_LESS_THAN, OP_F_UNORD_LESS_THAN, OP_F_ORD_GREATER_THAN, OP_F_UNORD_GREATER_THAN,
    OP_F_ORD_LESS_THAN_EQUAL, OP_F_UNORD_LESS_THAN_EQUAL, OP_F_ORD_GREATER_THAN_EQUAL,
    OP_F_UNORD_GREATER_THAN_EQUAL,
];

fn instructions(words: &[u32]) -> Vec<(usize, u32, usize)> {
    let mut out = Vec::new();
    let mut at = 5;
    while at < words.len() {
        let len = (words[at] >> 16) as usize;
        out.push((at, words[at] & 0xffff, len));
        at += len;
    }
    out
}

#[test]
fn dead_code_removal_keeps_physical_loads_helper_queries_group_ops_and_pointer_writes() {
    use super::builder::SpirvBuilder;

    let mut b = SpirvBuilder::new(EXEC_MODEL_FRAGMENT, "main");
    let label = b.alloc_id();
    let uint = b.ty_u32();
    let int = b.ty_i32();
    let float = b.ty_f32();
    let boolean = b.ty_bool();
    let ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, uint);
    let address = b.const_u64(0x1000);
    let ptr = b.emit_res(OP_CONVERT_U_TO_PTR, ptr_ty, &[address]);
    b.load_aligned(uint, ptr, 4);
    b.emit_res(OP_IS_HELPER_INVOCATION_EXT, boolean, &[]);
    let scope = b.const_u32(SCOPE_SUBGROUP);
    b.emit_res(OP_GROUP_NON_UNIFORM_ELECT, boolean, &[scope]);
    let x = b.const_f32(1.5);
    let integral = b.local_var(float);
    let exponent = b.local_var(int);
    b.glsl(float, GLSL_MODF, &[x, integral]);
    b.glsl(float, GLSL_FREXP, &[x, exponent]);
    b.glsl(float, GLSL_F_ABS, &[x]);
    let sum = b.emit_res(OP_I_ADD, uint, &[scope, scope]);
    b.name(sum, "unused_sum");
    let prod = b.emit_res(OP_I_MUL, uint, &[sum, sum]);
    b.decorate(prod, DEC_NO_CONTRACTION, &[]);
    b.emit(OP_RETURN, &[]);

    let words = b.finish(label);

    let ops = instructions(&words);
    for op in [OP_LOAD, OP_IS_HELPER_INVOCATION_EXT, OP_GROUP_NON_UNIFORM_ELECT] {
        assert!(ops.iter().any(|&(_, code, _)| code == op), "dropped opcode {op}");
    }
    assert!(!ops.iter().any(|&(_, op, _)| matches!(op, OP_I_ADD | OP_I_MUL)));
    assert!(!ops.iter().any(|&(at, op, _)| op == OP_NAME && words[at + 1] == sum));
    assert!(!ops.iter().any(|&(at, op, _)| op == OP_DECORATE && words[at + 1] == prod));
    let glsl: Vec<_> = ops.iter()
        .filter(|&&(_, op, _)| op == OP_EXT_INST)
        .map(|&(at, _, _)| words[at + 4])
        .collect();
    assert_eq!(glsl, [GLSL_MODF, GLSL_FREXP]);
}

#[test]
fn dropping_a_phi_revisits_the_value_on_its_back_edge() {
    use super::builder::SpirvBuilder;

    let mut b = SpirvBuilder::new(EXEC_MODEL_FRAGMENT, "main");
    let entry = b.alloc_id();
    let header = b.alloc_id();
    let back = b.alloc_id();
    let exit = b.alloc_id();
    let next = b.alloc_id();
    let uint = b.ty_u32();
    let one = b.const_u32(1);
    let cond = b.const_bool(false);
    b.branch(header);
    b.label(header);
    b.phi(uint, &[(one, entry), (next, back)]);
    b.loop_merge(exit, back);
    b.branch_cond(cond, back, exit);
    b.label(back);
    b.emit(OP_EXT_INST, &[uint, next, b.glsl_std450, GLSL_FIND_U_MSB, one]);
    b.branch(header);
    b.label(exit);
    b.emit(OP_RETURN, &[]);

    let words = b.finish(entry);

    assert!(!instructions(&words).iter().any(|&(_, op, _)| op == OP_EXT_INST));
}
