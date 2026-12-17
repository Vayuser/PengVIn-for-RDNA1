//! Subgroups are 32 invocations wide, as under `Wave64::Paired`, and run in lockstep: each step runs the instruction with the lowest
//! position among the running invocations, for every invocation at that position, so invocations
//! that took different arms of a selection or left a loop at different times meet again at the
//! merge block (the module's blocks come in structured order). Group operations combine the
//! invocations of that step. A workgroup barrier holds a subgroup until every invocation of the
//! workgroup reached one.
//!
//! Uniform and push-constant blocks read 0; outputs drop their stores. Physical storage is a word
//! map keyed by 4-aligned address; only aligned 32-bit words are read and written. Anything else
//! (an opcode this does not know, a shuffle from an inactive invocation, a non-uniform barrier)
//! is a test failure.

use std::collections::HashMap;

use super::super::ops::*;
use super::{Ids, spirv_insts};

const SUBGROUP: usize = 32;
const TURN: usize = 256;

#[derive(Clone, Copy, Debug)]
enum Ty {
    Bool,
    Int(u32),
    Float(u32),
    Vector(u32, u32),
    Array(u32, u64),
    Struct,
    Pointer(u32, u32),
    Other,
}

#[derive(Clone, Copy, Debug)]
enum Ptr {
    Var {
        var: u32,
        at: usize,
        ty: u32,
        shared: bool,
    },
    Phys {
        addr: u64,
        ty: u32,
    },
    Input {
        builtin: Option<u32>,
        at: usize,
    },
    Zero,
    Sink,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Running,
    AtBarrier,
    Done,
}

struct Lane {
    vals: Ids<Vec<u64>>,
    vars: HashMap<u32, Vec<u64>>,
    ptrs: HashMap<u32, Ptr>,
    pc: usize,
    cur: u32,
    prev: u32,
    run: Run,
    calls: Vec<(usize, u32, u32, u32)>,
}

pub(in crate::spirv) fn run_workgroup(
    words: &[u32],
    invocations: usize,
    mem: &mut HashMap<u64, u32>,
) {
    execute(&prepare(words), invocations, mem);
}

pub(super) struct Module<'a> {
    body: Vec<(u32, &'a [u32])>,
    types: Ids<Ty>,
    consts: Ids<Vec<u64>>,
    ty_of: Ids<u32>,
    builtins: HashMap<u32, u32>,
    globals: Vec<(u32, u32, Option<u32>)>,
    glsl: Option<u32>,
    params: HashMap<u32, Vec<u32>>,
    labels: HashMap<u32, usize>,
    starts: HashMap<u32, usize>,
    entry_pc: usize,
}

fn count(types: &Ids<Ty>, ty: u32) -> usize {
    match types.get(&ty).copied().unwrap_or(Ty::Other) {
        Ty::Vector(_, n) => n as usize,
        Ty::Array(elem, n) => n as usize * count(types, elem),
        _ => 1,
    }
}

fn width(types: &Ids<Ty>, ty: u32) -> u32 {
    match types.get(&ty).copied().unwrap_or(Ty::Other) {
        Ty::Int(w) | Ty::Float(w) => w,
        Ty::Bool => 1,
        Ty::Vector(c, _) => width(types, c),
        other => panic!("no width for {other:?}"),
    }
}

pub(super) fn prepare(words: &[u32]) -> Module<'_> {
    let mut insts = spirv_insts(words);
    let mut types = Ids::new(words[3]);
    let mut consts: Ids<Vec<u64>> = Ids::new(words[3]);
    let mut ty_of = Ids::new(words[3]);
    let mut builtins: HashMap<u32, u32> = HashMap::new();
    let mut globals: Vec<(u32, u32, Option<u32>)> = Vec::new();
    let mut glsl = None;
    let mut body_at = None;
    let mut body_end = None;
    let mut entry = None;
    let mut functions: Vec<(u32, usize)> = Vec::new();
    let mut params: HashMap<u32, Vec<u32>> = HashMap::new();
    for (idx, &(op, a)) in insts.iter().enumerate() {
        match op {
            OP_EXT_INST_IMPORT => {
                let name: Vec<u8> = a[1..]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .take_while(|&b| b != 0)
                    .collect();
                if name == b"GLSL.std.450" {
                    glsl = Some(a[0]);
                }
            }
            OP_DECORATE if a.len() >= 3 && a[1] == DEC_BUILTIN => {
                builtins.insert(a[0], a[2]);
            }
            OP_TYPE_BOOL => {
                types.insert(a[0], Ty::Bool);
            }
            OP_TYPE_INT => {
                types.insert(a[0], Ty::Int(a[1]));
            }
            OP_TYPE_FLOAT => {
                types.insert(a[0], Ty::Float(a[1]));
            }
            OP_TYPE_VECTOR => {
                types.insert(a[0], Ty::Vector(a[1], a[2]));
            }
            OP_TYPE_ARRAY => {
                types.insert(a[0], Ty::Array(a[1], consts[&a[2]][0]));
            }
            OP_TYPE_STRUCT => {
                types.insert(a[0], Ty::Struct);
            }
            OP_TYPE_POINTER => {
                types.insert(a[0], Ty::Pointer(a[1], a[2]));
            }
            OP_CONSTANT => {
                let v = if a.len() >= 4 {
                    u64::from(a[2]) | (u64::from(a[3]) << 32)
                } else {
                    u64::from(a[2])
                };
                consts.insert(a[1], vec![v]);
                ty_of.insert(a[1], a[0]);
            }
            OP_CONSTANT_TRUE | OP_CONSTANT_FALSE => {
                consts.insert(a[1], vec![u64::from(op == OP_CONSTANT_TRUE)]);
                ty_of.insert(a[1], a[0]);
            }
            OP_CONSTANT_COMPOSITE => {
                let parts = a[2..].iter().flat_map(|id| consts[id].iter().copied()).collect();
                consts.insert(a[1], parts);
                ty_of.insert(a[1], a[0]);
            }
            OP_VARIABLE if body_at.is_none() => globals.push((a[1], a[0], a.get(3).copied())),
            OP_ENTRY_POINT => entry = Some(a[1]),
            OP_FUNCTION => {
                body_at.get_or_insert(idx);
                functions.push((a[1], idx));
            }
            OP_FUNCTION_PARAMETER => {
                let &(function, _) = functions.last().expect("a parameter outside a function");
                params.entry(function).or_default().push(a[1]);
                ty_of.insert(a[1], a[0]);
            }
            OP_FUNCTION_CALL => {
                ty_of.insert(a[1], a[0]);
            }
            OP_FUNCTION_END => body_end = Some(idx),
            _ => {}
        }
    }
    for &(op, a) in &insts {
        if op == OP_CONSTANT_NULL || op == OP_UNDEF {
            consts.insert(a[1], vec![0; count(&types, a[0])]);
            ty_of.insert(a[1], a[0]);
        }
    }
    let first = body_at.expect("entry function");
    insts.truncate(body_end.expect("function end"));
    let body = insts.split_off(first);
    let mut labels: HashMap<u32, usize> = HashMap::new();
    for (idx, &(op, a)) in body.iter().enumerate() {
        if op == OP_LABEL {
            labels.insert(a[0], idx);
        }
    }
    let starts: HashMap<u32, usize> = functions
        .iter()
        .map(|&(function, at)| {
            let label = (at - first..body.len())
                .find(|&k| body[k].0 == OP_LABEL)
                .expect("a function with no block");
            (function, label)
        })
        .collect();
    let entry_pc = starts[&entry.expect("an entry point")];

    Module {
        body, types, consts, ty_of, builtins, globals, glsl,
        params, labels, starts, entry_pc,
    }
}

pub(super) fn execute(module: &Module<'_>, invocations: usize, mem: &mut HashMap<u64, u32>) {
    let Module {
        body, types, consts, ty_of, builtins, globals, glsl, params, labels, starts, entry_pc,
    } = module;
    let mut ty_of = ty_of.clone();
    let mask = |w: u32| if w >= 64 { u64::MAX } else { (1u64 << w) - 1 };
    let float = |x: u64| f32::from_bits(x as u32);
    let bits = |x: f32| u64::from(x.to_bits());
    let half = |h: u16| {
        let (sign, exp, frac) = (u32::from(h >> 15), u32::from(h >> 10 & 0x1F), u32::from(h & 0x3FF));
        let magnitude = match exp {
            0 => frac as f32 * (2f32).powi(-24),
            31 if frac == 0 => f32::INFINITY,
            31 => f32::NAN,
            _ => f32::from_bits((exp + 112) << 23 | frac << 13),
        };
        if sign == 1 { -magnitude } else { magnitude }
    };
    let sext = |x: u64, w: u32| {
        if w >= 64 {
            x as i64
        } else {
            ((x << (64 - w)) as i64) >> (64 - w)
        }
    };

    let mut shared: HashMap<u32, Vec<u64>> = HashMap::new();
    let mut lanes: Vec<Lane> = Vec::with_capacity(invocations);
    for _ in 0..invocations {
        let mut lane = Lane {
            vals: consts.clone(),
            vars: HashMap::new(),
            ptrs: HashMap::new(),
            pc: *entry_pc,
            cur: 0,
            prev: 0,
            run: Run::Running,
            calls: Vec::new(),
        };
        for &(id, ptr_ty, init) in globals {
            let Ty::Pointer(class, pointee) = types[&ptr_ty] else {
                panic!("variable of no pointer type")
            };
            let fresh =
                || init.map_or_else(|| vec![0; count(types, pointee)], |i| consts[&i].clone());
            let ptr = match class {
                SC_WORKGROUP => {
                    shared.entry(id).or_insert_with(fresh);
                    Ptr::Var {
                        var: id,
                        at: 0,
                        ty: pointee,
                        shared: true,
                    }
                }
                SC_PRIVATE => {
                    lane.vars.insert(id, fresh());
                    Ptr::Var {
                        var: id,
                        at: 0,
                        ty: pointee,
                        shared: false,
                    }
                }
                SC_INPUT => Ptr::Input {
                    builtin: builtins.get(&id).copied(),
                    at: 0,
                },
                SC_OUTPUT => Ptr::Sink,
                _ => Ptr::Zero,
            };
            lane.ptrs.insert(id, ptr);
        }
        lanes.push(lane);
    }
    let builtin_value = |builtin: Option<u32>, lane: usize, at: usize| -> u64 {
        let v: [u64; 3] = match builtin {
            Some(BUILTIN_LOCAL_INVOCATION_INDEX) => [lane as u64, 0, 0],
            Some(BUILTIN_LOCAL_INVOCATION_ID) | Some(BUILTIN_GLOBAL_INVOCATION_ID) => {
                [lane as u64, 0, 0]
            }
            Some(BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID) => [(lane % SUBGROUP) as u64, 0, 0],
            Some(BUILTIN_SUBGROUP_ID) => [(lane / SUBGROUP) as u64, 0, 0],
            Some(BUILTIN_SUBGROUP_SIZE) => [SUBGROUP as u64, 0, 0],
            Some(BUILTIN_NUM_WORKGROUPS) => [1, 1, 1],
            _ => [0, 0, 0],
        };
        v[at]
    };

    let subgroups = invocations.div_ceil(SUBGROUP);
    let mut steps = 0usize;
    let mut active = Vec::with_capacity(SUBGROUP);
    loop {
        for sg in 0..subgroups {
            let range = sg * SUBGROUP..((sg + 1) * SUBGROUP).min(invocations);
            for _ in 0..TURN {
                steps += 1;
                assert!(steps < 20_000_000, "SIMT evaluator did not terminate");
                let Some(pc) = range
                    .clone()
                    .filter(|&l| lanes[l].run == Run::Running)
                    .map(|l| lanes[l].pc)
                    .min()
                else {
                    break;
                };
                active.clear();
                active.extend(range.clone().filter(|&l| lanes[l].run == Run::Running && lanes[l].pc == pc));
                let (op, a) = body[pc];
                match op {
                    OP_CONTROL_BARRIER => {
                        for &l in &active {
                            lanes[l].run = Run::AtBarrier;
                        }
                        continue;
                    }
                    OP_GROUP_NON_UNIFORM_BALLOT
                    | OP_GROUP_NON_UNIFORM_INVERSE_BALLOT
                    | OP_GROUP_NON_UNIFORM_BROADCAST
                    | OP_GROUP_NON_UNIFORM_BROADCAST_FIRST
                    | OP_GROUP_NON_UNIFORM_ELECT
                    | OP_GROUP_NON_UNIFORM_SHUFFLE
                    | OP_GROUP_NON_UNIFORM_SHUFFLE_XOR
                    | OP_GROUP_NON_UNIFORM_QUAD_SWAP
                    | OP_GROUP_NON_UNIFORM_QUAD_BROADCAST
                    | OP_GROUP_NON_UNIFORM_ALL
                    | OP_GROUP_NON_UNIFORM_ANY
                    | OP_GROUP_NON_UNIFORM_I_ADD
                    | OP_GROUP_NON_UNIFORM_U_MIN
                    | OP_GROUP_NON_UNIFORM_U_MAX
                    | OP_GROUP_NON_UNIFORM_S_MIN
                    | OP_GROUP_NON_UNIFORM_S_MAX
                    | OP_GROUP_NON_UNIFORM_BITWISE_AND
                    | OP_GROUP_NON_UNIFORM_BITWISE_OR
                    | OP_GROUP_NON_UNIFORM_BITWISE_XOR => {
                        assert_eq!(
                            lanes[active[0]].vals[&a[2]][0], 3,
                            "group operation of a scope other than the subgroup"
                        );
                        let w = width(types, a[0]);
                        let val = |l: usize, id: u32| -> u64 { lanes[l].vals[&id][0] };
                        let from = |l: usize, src: usize| -> u64 {
                            let t = range.start + src;
                            assert!(
                                active.contains(&t),
                                "group operation reads invocation {t}, not active with {l}"
                            );
                            val(t, a[3])
                        };
                        let in_sg = |l: usize| l - range.start;
                        let mut uniform = None;
                        let mut out = Vec::with_capacity(active.len());
                        for &l in &active {
                            let value = match op {
                                OP_GROUP_NON_UNIFORM_INVERSE_BALLOT => {
                                    let words = &lanes[l].vals[&a[3]];
                                    let i = in_sg(l);
                                    words[i / 32] >> (i % 32) & 1
                                }
                                OP_GROUP_NON_UNIFORM_BROADCAST | OP_GROUP_NON_UNIFORM_SHUFFLE => {
                                    from(l, val(l, a[4]) as usize)
                                }
                                OP_GROUP_NON_UNIFORM_SHUFFLE_XOR => from(l, in_sg(l) ^ val(l, a[4]) as usize),
                                OP_GROUP_NON_UNIFORM_QUAD_SWAP => {
                                    let flip = [1, 2, 3][val(l, a[4]) as usize];
                                    from(l, in_sg(l) ^ flip)
                                }
                                OP_GROUP_NON_UNIFORM_QUAD_BROADCAST => {
                                    from(l, (in_sg(l) & !3) | val(l, a[4]) as usize)
                                }
                                OP_GROUP_NON_UNIFORM_ELECT => u64::from(l == active[0]),
                                _ => *uniform.get_or_insert_with(|| match op {
                                    OP_GROUP_NON_UNIFORM_BALLOT => active.iter()
                                        .filter(|&&t| val(t, a[3]) != 0)
                                        .fold(0u64, |m, &t| m | 1 << in_sg(t)),
                                    OP_GROUP_NON_UNIFORM_BROADCAST_FIRST => val(active[0], a[3]),
                                    OP_GROUP_NON_UNIFORM_ALL => u64::from(active.iter().all(|&t| val(t, a[3]) != 0)),
                                    OP_GROUP_NON_UNIFORM_ANY => u64::from(active.iter().any(|&t| val(t, a[3]) != 0)),
                                    _ => {
                                        assert_eq!(a[3], GROUP_OPERATION_REDUCE, "only reductions");
                                        let xs = active.iter().map(|&t| val(t, a[4]));
                                        match op {
                                            OP_GROUP_NON_UNIFORM_I_ADD => xs.fold(0, u64::wrapping_add),
                                            OP_GROUP_NON_UNIFORM_U_MIN => xs.min().unwrap(),
                                            OP_GROUP_NON_UNIFORM_U_MAX => xs.max().unwrap(),
                                            OP_GROUP_NON_UNIFORM_S_MIN => xs.min_by_key(|&x| sext(x, w)).unwrap(),
                                            OP_GROUP_NON_UNIFORM_S_MAX => xs.max_by_key(|&x| sext(x, w)).unwrap(),
                                            OP_GROUP_NON_UNIFORM_BITWISE_AND => xs.fold(u64::MAX, |s, x| s & x),
                                            OP_GROUP_NON_UNIFORM_BITWISE_OR => xs.fold(0, |s, x| s | x),
                                            OP_GROUP_NON_UNIFORM_BITWISE_XOR => xs.fold(0, |s, x| s ^ x),
                                            _ => unreachable!(),
                                        }
                                    }
                                }),
                            };
                            out.push(value & mask(w));
                        }
                        for (&l, value) in active.iter().zip(out) {
                            let r = if op == OP_GROUP_NON_UNIFORM_BALLOT { vec![value, 0, 0, 0] } else { vec![value] };
                            lanes[l].vals.insert(a[1], r);
                            lanes[l].pc += 1;
                        }
                        ty_of.insert(a[1], a[0]);
                        continue;
                    }
                    _ => {}
                }
                for &l in &active {
                    let lane = &mut lanes[l];
                    lane.pc += 1;
                    let v = |id: &u32| lane.vals[id].as_slice();
                    let s = |id: &u32| -> u64 { v(id)[0] };
                    let w = || width(types, a[0]);
                    let map2 = |f: &dyn Fn(u64, u64) -> u64| -> Vec<u64> {
                        let (x, y) = (v(&a[2]), v(&a[3]));
                        if let ([x], [y]) = (x, y) {
                            return vec![f(*x, *y)];
                        }
                        x.iter()
                            .zip(y.iter().cycle())
                            .map(|(&p, &q)| f(p, q))
                            .collect()
                    };
                    let result: Option<Vec<u64>> = match op {
                        OP_LABEL => {
                            lane.cur = a[0];
                            None
                        }
                        OP_SELECTION_MERGE
                        | OP_LOOP_MERGE
                        | OP_MEMORY_BARRIER
                        | OP_SET_MESH_OUTPUTS_EXT => None,
                        OP_VARIABLE => {
                            let Ty::Pointer(_, pointee) = types[&a[0]] else {
                                panic!("variable of no pointer type")
                            };
                            let init = a.get(3).map_or_else(|| vec![0; count(types, pointee)], |id| v(id).to_vec());
                            lane.vars.insert(a[1], init);
                            lane.ptrs.insert(
                                a[1],
                                Ptr::Var {
                                    var: a[1],
                                    at: 0,
                                    ty: pointee,
                                    shared: false,
                                },
                            );
                            None
                        }
                        OP_ACCESS_CHAIN => {
                            let mut ptr = lane.ptrs[&a[2]];
                            for index in &a[3..] {
                                let i = s(index) as usize;
                                ptr = match ptr {
                                    Ptr::Var {
                                        var,
                                        at,
                                        ty,
                                        shared,
                                    } => match types[&ty] {
                                        Ty::Array(elem, n) => {
                                            assert!((i as u64) < n, "array index {i} past {n}");
                                            Ptr::Var {
                                                var,
                                                at: at + i * count(types, elem),
                                                ty: elem,
                                                shared,
                                            }
                                        }
                                        Ty::Vector(c, n) => {
                                            assert!(i < n as usize, "vector index {i} past {n}");
                                            Ptr::Var {
                                                var,
                                                at: at + i,
                                                ty: c,
                                                shared,
                                            }
                                        }
                                        other => panic!("access chain into {other:?}"),
                                    },
                                    Ptr::Phys { addr, ty } => match types[&ty] {
                                        Ty::Struct if i == 0 => {
                                            let Ty::Pointer(_, member) = types[&a[0]] else {
                                                panic!()
                                            };
                                            Ptr::Phys { addr, ty: member }
                                        }
                                        other => {
                                            panic!("access chain into physical {other:?} by {i}")
                                        }
                                    },
                                    Ptr::Input { builtin, .. } => Ptr::Input { builtin, at: i },
                                    other => other,
                                };
                            }
                            lane.ptrs.insert(a[1], ptr);
                            None
                        }
                        OP_CONVERT_U_TO_PTR => {
                            let Ty::Pointer(_, pointee) = types[&a[0]] else {
                                panic!("conversion to no pointer type")
                            };
                            lane.ptrs.insert(
                                a[1],
                                Ptr::Phys {
                                    addr: s(&a[2]),
                                    ty: pointee,
                                },
                            );
                            None
                        }
                        OP_LOAD => {
                            let n = count(types, a[0]);
                            Some(match lane.ptrs[&a[2]] {
                                Ptr::Var {
                                    var,
                                    at,
                                    shared: is_shared,
                                    ..
                                } => {
                                    let store = if is_shared {
                                        &shared[&var]
                                    } else {
                                        &lane.vars[&var]
                                    };
                                    store[at..at + n].to_vec()
                                }
                                Ptr::Phys { addr, .. } => {
                                    assert!(
                                        addr % 4 == 0 && w() == 32,
                                        "physical load of {} bits at {addr:#x}",
                                        w()
                                    );
                                    (0..n as u64)
                                        .map(|k| {
                                            u64::from(*mem.get(&(addr + 4 * k)).unwrap_or_else(
                                                || panic!("unmapped load at {addr:#x}"),
                                            ))
                                        })
                                        .collect()
                                }
                                Ptr::Input { builtin, at } => {
                                    (0..n).map(|k| builtin_value(builtin, l, at + k)).collect()
                                }
                                Ptr::Zero | Ptr::Sink => vec![0; n],
                            })
                        }
                        OP_STORE => {
                            let val = v(&a[1]);
                            match lane.ptrs[&a[0]] {
                                Ptr::Var {
                                    var,
                                    at,
                                    shared: true,
                                    ..
                                } => {
                                    shared.get_mut(&var).unwrap()[at..at + val.len()]
                                        .copy_from_slice(val);
                                }
                                Ptr::Var { var, at, .. } => {
                                    lane.vars.get_mut(&var).unwrap()[at..at + val.len()]
                                        .copy_from_slice(val);
                                }
                                Ptr::Phys { addr, .. } => {
                                    assert!(addr % 4 == 0, "unaligned physical store at {addr:#x}");
                                    for (k, &x) in val.iter().enumerate() {
                                        mem.insert(addr + 4 * k as u64, x as u32);
                                    }
                                }
                                Ptr::Sink => {}
                                other => panic!("store through {other:?}"),
                            }
                            None
                        }
                        OP_ATOMIC_I_ADD | OP_ATOMIC_OR => {
                            let value = s(&a[5]);
                            let apply = |old: u64| match op {
                                OP_ATOMIC_I_ADD => old.wrapping_add(value),
                                _ => old | value,
                            } & mask(w());
                            let old = match lane.ptrs[&a[2]] {
                                Ptr::Phys { addr, .. } => {
                                    let old = u64::from(mem.get(&addr).copied().unwrap_or(0));
                                    mem.insert(addr, apply(old) as u32);
                                    old
                                }
                                Ptr::Var { var, at, shared: is_shared, .. } => {
                                    let store = if is_shared {
                                        shared.get_mut(&var).expect("a shared variable")
                                    } else {
                                        lane.vars.get_mut(&var).expect("a variable")
                                    };
                                    let old = store[at];
                                    store[at] = apply(old);
                                    old
                                }
                                other => panic!("atomic through {other:?}"),
                            };
                            Some(vec![old])
                        }
                        OP_COPY_OBJECT | OP_U_CONVERT => Some(v(&a[2]).to_vec()),
                        OP_BITCAST => {
                            let src = v(&a[2]);
                            let dst_ty = types.get(&a[0]).copied();
                            let src_ty = types.get(&ty_of[&a[2]]).copied();
                            match (src_ty, dst_ty) {
                                (Some(Ty::Int(64)), Some(Ty::Vector(_, 2))) => {
                                    let x = src[0];
                                    Some(vec![x & 0xFFFF_FFFF, (x >> 32) & 0xFFFF_FFFF])
                                }
                                (Some(Ty::Vector(_, 2)), Some(Ty::Int(64))) => {
                                    let lo = src[0] & 0xFFFF_FFFF;
                                    let hi = src[1] & 0xFFFF_FFFF;
                                    Some(vec![lo | (hi << 32)])
                                }
                                _ => Some(src.to_vec()),
                            }
                        }
                        OP_S_CONVERT => {
                            let from = width(types, ty_of[&a[2]]);
                            Some(v(&a[2]).iter().map(|&x| sext(x, from) as u64).collect())
                        }
                        OP_COMPOSITE_EXTRACT => {
                            let c = v(&a[2]);
                            Some(vec![c[a[3] as usize]])
                        }
                        OP_VECTOR_EXTRACT_DYNAMIC => {
                            let c = v(&a[2]);
                            Some(vec![c[s(&a[3]) as usize]])
                        }
                        OP_COMPOSITE_CONSTRUCT => Some(a[2..].iter().flat_map(&v).copied().collect()),
                        OP_COMPOSITE_INSERT => {
                            let mut c = v(&a[3]).to_vec();
                            c[a[4] as usize] = s(&a[2]);
                            Some(c)
                        }
                        OP_I_ADD_CARRY => {
                            let (r, c) = (s(&a[2]) as u32).overflowing_add(s(&a[3]) as u32);
                            Some(vec![u64::from(r), u64::from(c)])
                        }
                        OP_I_ADD => Some(map2(&|x, y| x.wrapping_add(y))),
                        OP_F_ADD => Some(map2(&|x, y| bits(float(x) + float(y)))),
                        OP_F_SUB => Some(map2(&|x, y| bits(float(x) - float(y)))),
                        OP_F_MUL => Some(map2(&|x, y| bits(float(x) * float(y)))),
                        OP_F_NEGATE => Some(v(&a[2]).iter().map(|x| x ^ 0x8000_0000).collect()),
                        OP_IS_NAN => Some(v(&a[2]).iter().map(|&x| u64::from(float(x).is_nan())).collect()),
                        OP_IS_INF => {
                            Some(v(&a[2]).iter().map(|&x| u64::from(float(x).is_infinite())).collect())
                        }
                        OP_F_ORD_EQUAL
                        | OP_F_UNORD_NOT_EQUAL
                        | OP_F_ORD_LESS_THAN
                        | OP_F_ORD_GREATER_THAN
                        | OP_F_ORD_LESS_THAN_EQUAL
                        | OP_F_ORD_GREATER_THAN_EQUAL => Some(map2(&|x, y| {
                            let (p, q) = (float(x), float(y));
                            u64::from(match op {
                                OP_F_ORD_EQUAL => p == q,
                                OP_F_UNORD_NOT_EQUAL => p != q,
                                OP_F_ORD_LESS_THAN => p < q,
                                OP_F_ORD_GREATER_THAN => p > q,
                                OP_F_ORD_LESS_THAN_EQUAL => p <= q,
                                _ => p >= q,
                            })
                        })),
                        OP_I_SUB => Some(map2(&|x, y| x.wrapping_sub(y))),
                        OP_I_MUL => Some(map2(&|x, y| x.wrapping_mul(y))),
                        OP_U_DIV => Some(map2(&|x, y| x.checked_div(y).expect("division by zero"))),
                        OP_U_MOD => Some(map2(&|x, y| x.checked_rem(y).expect("division by zero"))),
                        OP_BITWISE_AND => Some(map2(&|x, y| x & y)),
                        OP_BITWISE_OR => Some(map2(&|x, y| x | y)),
                        OP_BITWISE_XOR => Some(map2(&|x, y| x ^ y)),
                        OP_NOT => Some(v(&a[2]).iter().map(|x| !x).collect()),
                        OP_BIT_COUNT => Some(v(&a[2]).iter().map(|x| u64::from(x.count_ones())).collect()),
                        OP_SHIFT_LEFT_LOGICAL
                        | OP_SHIFT_RIGHT_LOGICAL
                        | OP_SHIFT_RIGHT_ARITHMETIC => {
                            let wd = w();
                            Some(map2(&|x, n| {
                                assert!(n < u64::from(wd), "shift by {n} of a {wd}-bit value");
                                match op {
                                    OP_SHIFT_LEFT_LOGICAL => x << n,
                                    OP_SHIFT_RIGHT_LOGICAL => x >> n,
                                    _ => (sext(x, wd) >> n) as u64,
                                }
                            }))
                        }
                        OP_BITFIELD_U_EXTRACT => {
                            let (x, off, n) = (s(&a[2]), s(&a[3]), s(&a[4]));
                            Some(vec![if n == 0 {
                                0
                            } else {
                                (x >> off) & mask(n as u32)
                            }])
                        }
                        OP_I_EQUAL
                        | OP_I_NOT_EQUAL
                        | OP_U_LESS_THAN
                        | OP_U_LESS_THAN_EQUAL
                        | OP_U_GREATER_THAN
                        | OP_U_GREATER_THAN_EQUAL
                        | OP_S_LESS_THAN
                        | OP_S_LESS_THAN_EQUAL
                        | OP_S_GREATER_THAN
                        | OP_S_GREATER_THAN_EQUAL
                        | OP_LOGICAL_AND
                        | OP_LOGICAL_OR
                        | OP_LOGICAL_EQUAL
                        | OP_LOGICAL_NOT_EQUAL => {
                            let wd = width(types, ty_of[&a[2]]);
                            Some(map2(&|x, y| {
                                let (p, q) = (sext(x, wd), sext(y, wd));
                                u64::from(match op {
                                    OP_I_EQUAL | OP_LOGICAL_EQUAL => x == y,
                                    OP_I_NOT_EQUAL | OP_LOGICAL_NOT_EQUAL => x != y,
                                    OP_U_LESS_THAN => x < y,
                                    OP_U_LESS_THAN_EQUAL => x <= y,
                                    OP_U_GREATER_THAN => x > y,
                                    OP_U_GREATER_THAN_EQUAL => x >= y,
                                    OP_S_LESS_THAN => p < q,
                                    OP_S_LESS_THAN_EQUAL => p <= q,
                                    OP_S_GREATER_THAN => p > q,
                                    OP_S_GREATER_THAN_EQUAL => p >= q,
                                    OP_LOGICAL_AND => x != 0 && y != 0,
                                    _ => x != 0 || y != 0,
                                })
                            }))
                        }
                        OP_LOGICAL_NOT => {
                            Some(v(&a[2]).iter().map(|&x| u64::from(x == 0)).collect())
                        }
                        OP_SELECT => {
                            let (c, t, f) = (v(&a[2]), v(&a[3]), v(&a[4]));
                            Some(
                                t.iter()
                                    .zip(f)
                                    .zip(c.iter().cycle())
                                    .map(|((&t, &f), &c)| if c != 0 { t } else { f })
                                    .collect(),
                            )
                        }
                        OP_EXT_INST => {
                            assert_eq!(
                                Some(a[2]),
                                *glsl,
                                "extended instruction set other than GLSL.std.450"
                            );
                            let wd = w();
                            let x = s(&a[4]);
                            let y = a.get(5).map(&s);
                            Some(match a[3] {
                                GLSL_UNPACK_HALF_2X16 => {
                                    vec![bits(half(x as u16)), bits(half((x >> 16) as u16))]
                                }
                                GLSL_F_ABS => v(&a[4]).iter().map(|&x| x & 0x7FFF_FFFF).collect(),
                                GLSL_N_MIN => vec![bits(float(x).min(float(y.unwrap())))],
                                GLSL_N_MAX => vec![bits(float(x).max(float(y.unwrap())))],
                                GLSL_FMA => v(&a[4])
                                    .iter()
                                    .zip(v(&a[5]))
                                    .zip(v(&a[6]))
                                    .map(|((&a, &b), &c)| bits(float(a).mul_add(float(b), float(c))))
                                    .collect(),
                                GLSL_U_MIN => vec![x.min(y.unwrap())],
                                GLSL_U_MAX => vec![x.max(y.unwrap())],
                                GLSL_S_MIN => {
                                    vec![if sext(x, wd) <= sext(y.unwrap(), wd) { x } else { y.unwrap() }]
                                }
                                GLSL_S_MAX => {
                                    vec![if sext(x, wd) >= sext(y.unwrap(), wd) { x } else { y.unwrap() }]
                                }
                                GLSL_S_CLAMP => {
                                    let (lo, hi) = (y.unwrap(), s(&a[6]));
                                    let above = if sext(x, wd) < sext(lo, wd) { lo } else { x };
                                    vec![if sext(above, wd) > sext(hi, wd) { hi } else { above }]
                                }
                                GLSL_FIND_I_LSB => vec![if x & mask(wd) == 0 {
                                    mask(wd)
                                } else {
                                    u64::from(x.trailing_zeros())
                                }],
                                GLSL_FIND_U_MSB => vec![if x & mask(wd) == 0 {
                                    mask(wd)
                                } else {
                                    u64::from(63 - x.leading_zeros())
                                }],
                                other => {
                                    panic!("GLSL.std.450 instruction {other} in the SIMT evaluator")
                                }
                            })
                        }
                        OP_PHI => {
                            let prev = lane.prev;
                            let picked = a[2..]
                                .as_chunks::<2>().0.iter()
                                .find(|p| p[1] == prev)
                                .map(|p| v(&p[0]).to_vec());
                            Some(picked.expect("matching phi predecessor"))
                        }
                        OP_BRANCH => {
                            lane.prev = lane.cur;
                            lane.pc = labels[&a[0]];
                            None
                        }
                        OP_BRANCH_CONDITIONAL => {
                            let target = if s(&a[0]) != 0 { a[1] } else { a[2] };
                            lane.prev = lane.cur;
                            lane.pc = labels[&target];
                            None
                        }
                        OP_SWITCH => {
                            let sel = s(&a[0]);
                            let target = a[2..]
                                .as_chunks::<2>().0.iter()
                                .find(|p| u64::from(p[0]) == sel)
                                .map_or(a[1], |p| p[1]);
                            lane.prev = lane.cur;
                            lane.pc = labels[&target];
                            None
                        }
                        OP_FUNCTION_CALL => {
                            let args: Vec<_> = a[3..].iter().map(|id| v(id).to_vec()).collect();
                            for (&param, arg) in params.get(&a[2]).into_iter().flatten().zip(args) {
                                lane.vals.insert(param, arg);
                            }
                            lane.calls.push((lane.pc, lane.cur, lane.prev, a[1]));
                            lane.pc = starts[&a[2]];
                            None
                        }
                        OP_RETURN | OP_RETURN_VALUE => {
                            let value = (op == OP_RETURN_VALUE).then(|| v(&a[0]).to_vec());
                            match lane.calls.pop() {
                                Some((pc, cur, prev, result)) => {
                                    (lane.pc, lane.cur, lane.prev) = (pc, cur, prev);
                                    if let Some(value) = value {
                                        lane.vals.insert(result, value);
                                    }
                                }
                                None => lane.run = Run::Done,
                            }
                            None
                        }
                        OP_UNREACHABLE => panic!("invocation {l} reached OpUnreachable"),
                        other => panic!("SPIR-V opcode {other} in the SIMT evaluator"),
                    };
                    if let Some(mut r) = result {
                        let bits = match types.get(&a[0]) {
                            Some(Ty::Vector(..) | Ty::Int(_) | Ty::Float(_) | Ty::Bool) => mask(w()),
                            _ => u64::MAX,
                        };
                        for x in &mut r {
                            *x &= bits;
                        }
                        lane.vals.insert(a[1], r);
                        ty_of.insert(a[1], a[0]);
                    }
                }
            }
        }
        if lanes.iter().any(|l| l.run == Run::Running) {
            continue;
        }
        if lanes.iter().all(|l| l.run == Run::Done) {
            break;
        }
        assert!(
            lanes.iter().all(|l| l.run == Run::AtBarrier),
            "a workgroup barrier not reached by every invocation"
        );
        for lane in &mut lanes {
            lane.run = Run::Running;
            lane.pc += 1;
        }
    }
}
