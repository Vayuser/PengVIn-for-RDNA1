//! Drops a store to a function variable that a later store to it in the same block overwrites
//! before anything reads it. Registers are function variables stored at every write, so a register
//! written twice in a block is stored twice.

use std::collections::HashMap;

use super::ops::*;

/// Removes the overwritten stores from every function of a finished module.
pub(super) fn drop_overwritten_stores(
    words: &mut Vec<u32>,
    owners: Option<&mut Vec<super::op_tally::Key>>,
) {
    let mut dead = Vec::new();
    let mut at = 5;
    while at < words.len() {
        if words[at] & 0xffff == OP_FUNCTION {
            let end = function_end(words, at);
            overwritten_in(words, at, end, &mut dead);
            at = end;
        } else {
            at += (words[at] >> 16) as usize;
        }
    }
    if dead.is_empty() {
        return;
    }
    dead.sort_unstable();
    let mut dead = dead.into_iter().peekable();
    let mut out = Vec::with_capacity(words.len());
    let mut out_owners = owners.as_ref().map(|o| Vec::with_capacity(o.len()));
    let mut at = 0;
    let mut k = 0;
    out.extend_from_slice(&words[..5]);
    at += 5;
    while at < words.len() {
        let len = (words[at] >> 16) as usize;
        if dead.next_if_eq(&at).is_none() {
            out.extend_from_slice(&words[at..at + len]);
            if let (Some(dst), Some(src)) = (out_owners.as_mut(), owners.as_ref()) {
                dst.push(src[k]);
            }
        }
        at += len;
        k += 1;
    }
    *words = out;
    if let (Some(dst), Some(src)) = (owners, out_owners) {
        *dst = src;
    }
}

fn function_end(words: &[u32], mut at: usize) -> usize {
    while words[at] & 0xffff != OP_FUNCTION_END {
        at += (words[at] >> 16) as usize;
    }
    at + (words[at] >> 16) as usize
}

fn instructions(words: &[u32], from: usize, to: usize) -> impl Iterator<Item = (usize, u32, &[u32])> {
    let mut at = from;
    std::iter::from_fn(move || {
        (at < to).then(|| {
            let len = (words[at] >> 16) as usize;
            let inst = (at, words[at] & 0xffff, &words[at + 1..at + len]);
            at += len;
            inst
        })
    })
}

fn overwritten_in(words: &[u32], from: usize, to: usize, dead: &mut Vec<usize>) {
    // Function variables whose id is used only as the pointer of a load or a store: nothing else
    // reaches their memory (no access chain, no call argument, no copy).
    let mut vars = Vec::new();
    for (_, op, a) in instructions(words, from, to) {
        if op == OP_VARIABLE && a[2] == SC_FUNCTION {
            let id = a[1] as usize;
            if id >= vars.len() {
                vars.resize(id + 1, false);
            }
            vars[id] = true;
        }
    }
    if vars.is_empty() {
        return;
    }
    let mut escape = |id: u32| {
        if let Some(var) = vars.get_mut(id as usize) {
            *var = false;
        }
    };
    for (_, op, a) in instructions(words, from, to) {
        if op == OP_SWITCH {
            // OpSwitch selector default [literal target]...
            for &id in a.iter().take(2) {
                escape(id);
            }
            for pair in a.get(2..).unwrap_or(&[]).as_chunks::<2>().0 {
                escape(pair[1]);
            }
            continue;
        }
        // Check only ID operands so literal words (component indices, GLSL.std.450 opcodes,
        // memory/image operand masks, merge controls, group operations) never collide with low
        // Function variable IDs and silently suppress dead-store elimination.
        let (before, after): (&[u32], &[u32]) = match op {
            OP_VARIABLE => (&a[..0], &a[..0]),
            OP_FUNCTION => (&a[..a.len().min(2)], a.get(3..).unwrap_or(&[])),
            OP_LOAD => (&a[..a.len().min(2)], &a[..0]),
            OP_STORE => (&a[..0], a.get(1..2).unwrap_or(&[])),
            OP_COMPOSITE_EXTRACT => (&a[..a.len().min(3)], &a[..0]),
            OP_COMPOSITE_INSERT | OP_VECTOR_SHUFFLE => (&a[..a.len().min(4)], &a[..0]),
            OP_EXT_INST
            | OP_GROUP_NON_UNIFORM_I_ADD
            | OP_GROUP_NON_UNIFORM_S_MIN
            | OP_GROUP_NON_UNIFORM_U_MIN
            | OP_GROUP_NON_UNIFORM_S_MAX
            | OP_GROUP_NON_UNIFORM_U_MAX
            | OP_GROUP_NON_UNIFORM_BITWISE_AND
            | OP_GROUP_NON_UNIFORM_BITWISE_OR
            | OP_GROUP_NON_UNIFORM_BITWISE_XOR => {
                (&a[..a.len().min(3)], a.get(4..).unwrap_or(&[]))
            }
            OP_SELECTION_MERGE => (&a[..a.len().min(1)], &a[..0]),
            OP_LOOP_MERGE => (&a[..a.len().min(2)], &a[..0]),
            OP_IMAGE_WRITE => (&a[..a.len().min(3)], a.get(4..).unwrap_or(&[])),
            OP_IMAGE_SAMPLE_IMPLICIT_LOD
            | OP_IMAGE_SAMPLE_EXPLICIT_LOD
            | OP_IMAGE_FETCH
            | OP_IMAGE_READ => (&a[..a.len().min(4)], a.get(5..).unwrap_or(&[])),
            OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD
            | OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD
            | OP_IMAGE_GATHER
            | OP_IMAGE_DREF_GATHER => (&a[..a.len().min(5)], a.get(6..).unwrap_or(&[])),
            _ => (a, &a[..0]),
        };
        for &id in before.iter().chain(after) {
            escape(id);
        }
    }
    // The last store to each variable in the current block, not read since.
    let mut pending: HashMap<u32, usize> = HashMap::new();
    for (at, op, a) in instructions(words, from, to) {
        match op {
            OP_LABEL | OP_FUNCTION_CALL => pending.clear(),
            OP_LOAD => {
                pending.remove(&a[2]);
            }
            OP_STORE if vars.get(a[0] as usize) == Some(&true) => {
                if let Some(earlier) = pending.insert(a[0], at) {
                    dead.push(earlier);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(op: u32, operands: &[u32]) -> Vec<u32> {
        let mut words = vec![((operands.len() as u32 + 1) << 16) | op];
        words.extend_from_slice(operands);
        words
    }

    #[test]
    fn a_store_read_through_an_access_chain_before_the_next_store_stays() {
        // %10 = variable; store %10 A; %11 = access chain %10 0; load %11; store %10 B
        let (ptr_ty, elem_ptr_ty, u32_ty, var, chain, loaded, zero, a, b) = (1, 2, 3, 10, 11, 12, 20, 21, 22);
        let body = [
            inst(OP_FUNCTION, &[u32_ty, 30, 0, 31]),
            inst(OP_LABEL, &[32]),
            inst(OP_VARIABLE, &[ptr_ty, var, SC_FUNCTION]),
            inst(OP_STORE, &[var, a]),
            inst(OP_ACCESS_CHAIN, &[elem_ptr_ty, chain, var, zero]),
            inst(OP_LOAD, &[u32_ty, loaded, chain]),
            inst(OP_STORE, &[var, b]),
            inst(OP_RETURN_VALUE, &[loaded]),
            inst(OP_FUNCTION_END, &[]),
        ];
        let mut words = vec![0x0723_0203, 0x0001_0600, 0, 40, 0];
        words.extend(body.iter().flatten());
        let before = words.clone();
        drop_overwritten_stores(&mut words, None);
        assert_eq!(words, before);
    }

    #[test]
    fn literal_operands_matching_function_var_id_do_not_suppress_dead_store_removal() {
        // Use a low Function variable id (%6) that collides with common SPIR-V literal words
        // (component index, GLSL.std.450 opcode, memory alignment / operand mask, switch case,
        // image operand mask).
        let (ptr_ty, u32_ty, var, a, b, ext_set, comp, other_ptr, sampled, coord, lod) =
            (1, 2, 6, 20, 21, 22, 23, 24, 25, 26, 27);
        let cases: &[(&str, Vec<u32>, bool)] = &[
            ("OpCompositeExtract index", inst(OP_COMPOSITE_EXTRACT, &[u32_ty, 40, comp, var]), true),
            ("OpExtInst opcode", inst(OP_EXT_INST, &[u32_ty, 40, ext_set, var, a]), true),
            ("OpLoad aligned literal", inst(OP_LOAD, &[u32_ty, 40, other_ptr, 2, var]), true),
            ("OpStore aligned literal", inst(OP_STORE, &[other_ptr, a, 2, var]), true),
            ("OpSwitch case literal", inst(OP_SWITCH, &[a, 50, var, 51]), true),
            (
                "OpImageSampleExplicitLod mask",
                inst(OP_IMAGE_SAMPLE_EXPLICIT_LOD, &[u32_ty, 40, sampled, coord, var, lod]),
                true,
            ),
            // Real ID use in OpExtInst argument (e.g. Modf/Frexp pointer arg) must keep the store.
            ("OpExtInst id operand", inst(OP_EXT_INST, &[u32_ty, 40, ext_set, 35, a, var]), false),
            // Real ID use as OpStore value operand must keep the store.
            ("OpStore value operand", inst(OP_STORE, &[other_ptr, var]), false),
        ];

        for (label, extra, should_drop) in cases {
            let body = [
                inst(OP_FUNCTION, &[u32_ty, 30, 0, 31]),
                inst(OP_LABEL, &[32]),
                inst(OP_VARIABLE, &[ptr_ty, var, SC_FUNCTION]),
                inst(OP_STORE, &[var, a]),
                extra.clone(),
                inst(OP_STORE, &[var, b]),
                inst(OP_RETURN_VALUE, &[b]),
                inst(OP_FUNCTION_END, &[]),
            ];
            let mut words = vec![0x0723_0203, 0x0001_0600, 0, 60, 0];
            words.extend(body.iter().flatten());
            let before_len = words.len();
            drop_overwritten_stores(&mut words, None);
            if *should_drop {
                assert_eq!(
                    words.len(),
                    before_len - 3,
                    "{label}: overwritten OpStore to %{var} should be dropped"
                );
            } else {
                assert_eq!(
                    words.len(),
                    before_len,
                    "{label}: real ID use of %{var} must preserve earlier OpStore"
                );
            }
        }
    }

    #[test]
    fn removes_stores_overwritten_in_reverse_order() {
        let (x, y, a, b) = (10, 11, 20, 21);
        let mut words = vec![0x0723_0203, 0x0001_0600, 0, 40, 0];
        words.extend(inst(OP_FUNCTION, &[1, 30, 0, 31]));
        words.extend(inst(OP_LABEL, &[32]));
        words.extend(inst(OP_VARIABLE, &[2, x, SC_FUNCTION]));
        words.extend(inst(OP_VARIABLE, &[2, y, SC_FUNCTION]));
        let mut expected = words.clone();
        words.extend(inst(OP_STORE, &[x, a]));
        words.extend(inst(OP_STORE, &[y, a]));
        let tail = [
            inst(OP_STORE, &[y, b]),
            inst(OP_STORE, &[x, b]),
            inst(OP_RETURN_VALUE, &[b]),
            inst(OP_FUNCTION_END, &[]),
        ];
        words.extend(tail.iter().flatten());
        expected.extend(tail.iter().flatten());

        drop_overwritten_stores(&mut words, None);

        assert_eq!(words, expected);
    }
}
