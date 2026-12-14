
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum HitOrigin {
    #[default]
    None,
    Single(usize),
    Multi(BTreeSet<usize>),
}

impl HitOrigin {
    fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    fn join(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::None, x) | (x, Self::None) => x.clone(),
            (Self::Single(a), Self::Single(b)) => {
                if a == b {
                    Self::Single(*a)
                } else {
                    let mut s = BTreeSet::new();
                    s.insert(*a);
                    s.insert(*b);
                    Self::Multi(s)
                }
            }
            (Self::Single(a), Self::Multi(s)) | (Self::Multi(s), Self::Single(a)) => {
                let mut out = s.clone();
                out.insert(*a);
                Self::Multi(out)
            }
            (Self::Multi(a), Self::Multi(b)) => {
                let mut out = a.clone();
                out.extend(b.iter().copied());
                Self::Multi(out)
            }
        }
    }

    fn to_vec(&self) -> Vec<usize> {
        match self {
            Self::None => Vec::new(),
            Self::Single(q) => vec![*q],
            Self::Multi(s) => s.iter().copied().collect(),
        }
    }

    fn intersects(&self, queries: &BTreeSet<usize>) -> bool {
        match self {
            Self::None => false,
            Self::Single(q) => queries.contains(q),
            Self::Multi(s) => s.iter().any(|q| queries.contains(q)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriNodeOff {
    Fixed(u32),
    PrimIdDynamic,
    VertexDynamic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ValFact {
    InstPtr {
        origin: HitOrigin,
        sentinel: Option<Value>,
    },
    InstNodeIdx {
        origin: HitOrigin,
        sentinel: Option<Value>,
    },
    InstNodeByteOff {
        origin: HitOrigin,
        sentinel: Option<Value>,
    },
    InstAddr {
        origin: HitOrigin,
        sentinel: Option<Value>,
        off: u32,
    },
    BlasBase {
        origin: HitOrigin,
        sentinel: Option<Value>,
    },
    BlasAddr {
        origin: HitOrigin,
        sentinel: Option<Value>,
        off: u32,
    },
    TriPtr { origin: HitOrigin },
    TriNodeIdx { origin: HitOrigin },
    TriNodeByteOff { origin: HitOrigin },
    TriNodePrimIdOff { origin: HitOrigin },
    TriAddr {
        origin: HitOrigin,
        sentinel: Option<Value>,
        off: TriNodeOff,
    },
    TlasShr8Lo { queries: BTreeSet<usize> },
    TlasLo { queries: BTreeSet<usize>, off: u32 },
    PrimIdSubtriOff,
    Mul12,
    Union(Vec<ValFact>),
    Tainted { origin: HitOrigin },
}

impl ValFact {
    fn hit_origin(&self) -> HitOrigin {
        match self {
            Self::InstPtr { origin, .. }
            | Self::InstNodeIdx { origin, .. }
            | Self::InstNodeByteOff { origin, .. }
            | Self::InstAddr { origin, .. }
            | Self::BlasBase { origin, .. }
            | Self::BlasAddr { origin, .. }
            | Self::TriPtr { origin }
            | Self::TriNodeIdx { origin }
            | Self::TriNodeByteOff { origin }
            | Self::TriNodePrimIdOff { origin }
            | Self::TriAddr { origin, .. }
            | Self::Tainted { origin } => origin.clone(),
            Self::Union(items) => items
                .iter()
                .fold(HitOrigin::None, |acc, f| acc.join(&f.hit_origin())),
            Self::TlasShr8Lo { .. }
            | Self::TlasLo { .. }
            | Self::PrimIdSubtriOff
            | Self::Mul12 => HitOrigin::None,
        }
    }

    fn join(a: &Self, b: &Self, def_val: Value) -> Self {
        if a == b {
            return a.clone();
        }
        if a.hit_origin().is_none() && !b.hit_origin().is_none() {
            return b.clone();
        }
        if !a.hit_origin().is_none() && b.hit_origin().is_none() {
            return a.clone();
        }
        let merge_sentinel = |sa: Option<Value>, sb: Option<Value>, joined: &HitOrigin| -> Option<Value> {
            match joined {
                HitOrigin::Single(_) => sa.or(sb),
                HitOrigin::Multi(_) => {
                    if sa == sb && sa.is_some() {
                        sa
                    } else {
                        None
                    }
                }
                HitOrigin::None => None,
            }
        };
        match (a, b) {
            (
                Self::InstPtr {
                    origin: oa,
                    sentinel: sa,
                },
                Self::InstPtr {
                    origin: ob,
                    sentinel: sb,
                },
            ) => {
                let origin = oa.join(ob);
                let sentinel = match &origin {
                    HitOrigin::Multi(_) => Some(def_val),
                    _ => sa.or(*sb),
                };
                Self::InstPtr { origin, sentinel }
            }
            (
                Self::InstNodeIdx {
                    origin: oa,
                    sentinel: sa,
                },
                Self::InstNodeIdx {
                    origin: ob,
                    sentinel: sb,
                },
            ) => {
                let origin = oa.join(ob);
                Self::InstNodeIdx {
                    sentinel: merge_sentinel(*sa, *sb, &origin),
                    origin,
                }
            }
            (
                Self::InstNodeByteOff {
                    origin: oa,
                    sentinel: sa,
                },
                Self::InstNodeByteOff {
                    origin: ob,
                    sentinel: sb,
                },
            ) => {
                let origin = oa.join(ob);
                Self::InstNodeByteOff {
                    sentinel: merge_sentinel(*sa, *sb, &origin),
                    origin,
                }
            }
            (
                Self::InstAddr {
                    origin: oa,
                    sentinel: sa,
                    off: fa,
                },
                Self::InstAddr {
                    origin: ob,
                    sentinel: sb,
                    off: fb,
                },
            ) if fa == fb => {
                let origin = oa.join(ob);
                Self::InstAddr {
                    sentinel: merge_sentinel(*sa, *sb, &origin),
                    origin,
                    off: *fa,
                }
            }
            (
                Self::BlasBase {
                    origin: oa,
                    sentinel: sa,
                },
                Self::BlasBase {
                    origin: ob,
                    sentinel: sb,
                },
            ) => {
                let origin = oa.join(ob);
                Self::BlasBase {
                    sentinel: merge_sentinel(*sa, *sb, &origin),
                    origin,
                }
            }
            (
                Self::BlasAddr {
                    origin: oa,
                    sentinel: sa,
                    off: fa,
                },
                Self::BlasAddr {
                    origin: ob,
                    sentinel: sb,
                    off: fb,
                },
            ) if fa == fb => {
                let origin = oa.join(ob);
                Self::BlasAddr {
                    sentinel: merge_sentinel(*sa, *sb, &origin),
                    origin,
                    off: *fa,
                }
            }
            (Self::TriPtr { origin: oa }, Self::TriPtr { origin: ob }) => Self::TriPtr {
                origin: oa.join(ob),
            },
            (Self::TriNodeIdx { origin: oa }, Self::TriNodeIdx { origin: ob }) => {
                Self::TriNodeIdx {
                    origin: oa.join(ob),
                }
            }
            (Self::TriNodeByteOff { origin: oa }, Self::TriNodeByteOff { origin: ob }) => {
                Self::TriNodeByteOff {
                    origin: oa.join(ob),
                }
            }
            (Self::TriNodePrimIdOff { origin: oa }, Self::TriNodePrimIdOff { origin: ob }) => {
                Self::TriNodePrimIdOff {
                    origin: oa.join(ob),
                }
            }
            (
                Self::TriAddr {
                    origin: oa,
                    sentinel: sa,
                    off: fa,
                },
                Self::TriAddr {
                    origin: ob,
                    sentinel: sb,
                    off: fb,
                },
            ) if fa == fb => {
                let origin = oa.join(ob);
                Self::TriAddr {
                    sentinel: merge_sentinel(*sa, *sb, &origin),
                    origin,
                    off: *fa,
                }
            }
            (Self::TlasShr8Lo { queries: qa }, Self::TlasShr8Lo { queries: qb }) => {
                let mut queries = qa.clone();
                queries.extend(qb.iter().copied());
                Self::TlasShr8Lo { queries }
            }
            (
                Self::TlasLo {
                    queries: qa,
                    off: fa,
                },
                Self::TlasLo {
                    queries: qb,
                    off: fb,
                },
            ) if fa == fb => {
                let mut queries = qa.clone();
                queries.extend(qb.iter().copied());
                Self::TlasLo { queries, off: *fa }
            }
            _ => {
                let is_structured_addr = |f: &Self| {
                    matches!(
                        f,
                        Self::InstAddr { .. }
                            | Self::BlasAddr { .. }
                            | Self::TriAddr { .. }
                            | Self::InstPtr { .. }
                            | Self::InstNodeIdx { .. }
                            | Self::InstNodeByteOff { .. }
                            | Self::TriPtr { .. }
                            | Self::TriNodeIdx { .. }
                            | Self::TriNodeByteOff { .. }
                            | Self::TriNodePrimIdOff { .. }
                            | Self::BlasBase { .. }
                    )
                };
                let mut items: Vec<ValFact> = Vec::new();
                let push_one = |f: &Self, items: &mut Vec<ValFact>| -> bool {
                    if let Self::Union(sub) = f {
                        for s in sub {
                            if !is_structured_addr(s) {
                                return false;
                            }
                            if let Some(slot) = items
                                .iter_mut()
                                .find(|ex| Self::same_variant_shape(ex, s))
                            {
                                *slot = Self::join(slot, s, def_val);
                            } else {
                                items.push(s.clone());
                            }
                        }
                        true
                    } else if is_structured_addr(f) {
                        if let Some(slot) = items
                            .iter_mut()
                            .find(|ex| Self::same_variant_shape(ex, f))
                        {
                            *slot = Self::join(slot, f, def_val);
                        } else {
                            items.push(f.clone());
                        }
                        true
                    } else {
                        false
                    }
                };
                if push_one(a, &mut items) && push_one(b, &mut items) && items.len() <= 4 {
                    if items.len() == 1 {
                        items.pop().unwrap()
                    } else {
                        Self::Union(items)
                    }
                } else {
                    let origin = a.hit_origin().join(&b.hit_origin());
                    Self::Tainted { origin }
                }
            }
        }
    }

    fn same_variant_shape(a: &Self, b: &Self) -> bool {
        match (a, b) {
            (Self::InstPtr { .. }, Self::InstPtr { .. })
            | (Self::InstNodeIdx { .. }, Self::InstNodeIdx { .. })
            | (Self::InstNodeByteOff { .. }, Self::InstNodeByteOff { .. })
            | (Self::BlasBase { .. }, Self::BlasBase { .. })
            | (Self::TriPtr { .. }, Self::TriPtr { .. })
            | (Self::TriNodeIdx { .. }, Self::TriNodeIdx { .. })
            | (Self::TriNodeByteOff { .. }, Self::TriNodeByteOff { .. })
            | (Self::TriNodePrimIdOff { .. }, Self::TriNodePrimIdOff { .. }) => true,
            (Self::InstAddr { off: fa, .. }, Self::InstAddr { off: fb, .. })
            | (Self::BlasAddr { off: fa, .. }, Self::BlasAddr { off: fb, .. }) => fa == fb,
            (Self::TriAddr { off: fa, .. }, Self::TriAddr { off: fb, .. }) => fa == fb,
            _ => false,
        }
    }

    fn add_const_off(&self, k: u32) -> Option<Self> {
        match self {
            Self::TlasLo { queries, off } => Some(Self::TlasLo {
                queries: queries.clone(),
                off: off.saturating_add(k),
            }),
            Self::InstAddr {
                origin,
                sentinel,
                off,
            } => Some(Self::InstAddr {
                origin: origin.clone(),
                sentinel: *sentinel,
                off: off.saturating_add(k),
            }),
            Self::BlasAddr {
                origin,
                sentinel,
                off,
            } => Some(Self::BlasAddr {
                origin: origin.clone(),
                sentinel: *sentinel,
                off: off.saturating_add(k),
            }),
            Self::TriAddr {
                origin,
                sentinel,
                off: TriNodeOff::Fixed(o),
            } => Some(Self::TriAddr {
                origin: origin.clone(),
                sentinel: *sentinel,
                off: TriNodeOff::Fixed(o.saturating_add(k)),
            }),
            Self::Union(items) => {
                let mapped: Vec<ValFact> =
                    items.iter().filter_map(|f| f.add_const_off(k)).collect();
                match mapped.len() {
                    0 => None,
                    1 => Some(mapped.into_iter().next().unwrap()),
                    _ => Some(Self::Union(mapped)),
                }
            }
            _ => None,
        }
    }
}

struct DataflowResult {
    facts: HashMap<Value, ValFact>,
    blas_base_loads: HashMap<Site, (HitOrigin, Option<Value>)>,
    excluded_arms: HashMap<Value, Vec<Bool>>,
}

fn lookup_fact(
    ir: &SsaProg,
    ex: &ExecInfo,
    facts: &HashMap<Value, ValFact>,
    v: Value,
    use_site: Site,
    meets: &mut Meets,
) -> Option<(Value, ValFact)> {
    let mut cur = v;
    let mut depth = 0usize;
    let use_guard = ex.guards[use_site.0][use_site.1];
    let mut base_cond: Option<Vec<(Bool, bool)>> = None;
    loop {
        let mut new_ok = true;
        let mut old_v: Option<Value> = None;
        if let Some(&def_site) = ir.def_inst.get(&cur)
            && let Some(def_g) = ex.guards[def_site.0][def_site.1]
            && use_guard != Some(def_g)
        {
            let def_inst = ir.inst(def_site);
            old_v = def_inst.writes.iter().find_map(|&(wr, wv)| {
                if wv == cur && matches!(wr, Reg::V(_)) {
                    def_inst.old_dst(wr)
                } else {
                    None
                }
            });
            if old_v.is_some() {
                let lc = base_cond.get_or_insert_with(|| ex.make_load_cond(use_site));
                let mut c_true = lc.clone();
                c_true.push((def_g, true));
                new_ok = ex.bdd.sat_cached(&c_true, meets);
                let mut c_false = lc.clone();
                c_false.push((def_g, false));
                if !ex.bdd.sat_cached(&c_false, meets) {
                    old_v = None;
                }
            }
        }
        if new_ok
            && let Some(f) = facts.get(&cur)
        {
            return Some((cur, f.clone()));
        }
        depth += 1;
        if depth >= 8 {
            break;
        }
        let Some(ov) = old_v else {
            break;
        };
        cur = ov;
    }
    None
}

fn run_attr_dataflow(
    ir: &SsaProg,
    ex: &ExecInfo,
    allowed_blocks: &HashSet<usize>,
    seeds: HashMap<Value, ValFact>,
    meets: &mut Meets,
) -> DataflowResult {
    let pinned_seeds: HashSet<Value> = seeds.keys().copied().collect();
    let mut facts = seeds;
    let mut blas_base_loads: HashMap<Site, (HitOrigin, Option<Value>)> = HashMap::new();
    let mut excluded_arms: HashMap<Value, Vec<Bool>> = HashMap::new();
    let mut lane_spills: HashMap<Value, BTreeMap<u32, ValFact>> = HashMap::new();

    let add_excluded = |map: &mut HashMap<Value, Vec<Bool>>, dst: Value, conds: &[Bool]| -> bool {
        if conds.is_empty() {
            return false;
        }
        let e = map.entry(dst).or_default();
        let before = e.len();
        for &c in conds {
            if !e.contains(&c) {
                e.push(c);
            }
        }
        e.len() != before
    };

    let update_fact = |facts: &mut HashMap<Value, ValFact>, dst: Value, cand: ValFact| -> bool {
        if pinned_seeds.contains(&dst) {
            return false;
        }
        if let Some(prev) = facts.get(&dst) {
            let joined = ValFact::join(prev, &cand, dst);
            if &joined != prev {
                facts.insert(dst, joined);
                return true;
            }
            false
        } else {
            facts.insert(dst, cand);
            true
        }
    };

    loop {
        let mut changed = false;

        for &b in &ir.rpo_order {
            if !allowed_blocks.contains(&b) {
                continue;
            }

            for phi in &ir.blocks[b].phis {
                if !matches!(phi.reg, Reg::V(_) | Reg::S(_)) {
                    continue;
                }
                if pinned_seeds.contains(&phi.value) {
                    continue;
                }
                let mut acc: Option<ValFact> = None;
                let mut tainted_acc: HitOrigin = HitOrigin::None;
                let mut unguarded_unknown_nonzero = false;
                let mut phi_excl: Vec<Bool> = Vec::new();
                for (&pr, &arg) in ir.blocks[b].preds.iter().zip(&phi.args) {
                    if ir.rpo[pr] == usize::MAX || arg.0 == u32::MAX {
                        continue;
                    }
                    if let Some(f) = facts.get(&arg) {
                        if matches!(f, ValFact::Tainted { .. }) && ex.out_exec[pr] != Bool::TRUE {
                            tainted_acc = tainted_acc.join(&f.hit_origin());
                            if !phi_excl.contains(&ex.out_exec[pr]) {
                                phi_excl.push(ex.out_exec[pr]);
                            }
                            continue;
                        }
                        acc = Some(match acc {
                            None => f.clone(),
                            Some(prev) => ValFact::join(&prev, f, phi.value),
                        });
                        if let Some(ex_c) = excluded_arms.get(&arg) {
                            for &c in ex_c {
                                if !phi_excl.contains(&c) {
                                    phi_excl.push(c);
                                }
                            }
                        }
                    } else if ir.const_val(arg) != Some(0) {
                        let pred_exec = ex.out_exec[pr];
                        if pred_exec == Bool::TRUE {
                            unguarded_unknown_nonzero = true;
                        } else if !phi_excl.contains(&pred_exec) {
                            phi_excl.push(pred_exec);
                        }
                    }
                }
                if let Some(f) = acc {
                    let final_fact = if f.hit_origin().is_none() && !tainted_acc.is_none() {
                        ValFact::Tainted {
                            origin: tainted_acc,
                        }
                    } else if unguarded_unknown_nonzero && !f.hit_origin().is_none() {
                        ValFact::Tainted {
                            origin: f.hit_origin(),
                        }
                    } else {
                        f
                    };
                    let has_hit = !final_fact.hit_origin().is_none();
                    changed |= update_fact(&mut facts, phi.value, final_fact);
                    if !phi_excl.is_empty() && has_hit {
                        changed |= add_excluded(&mut excluded_arms, phi.value, &phi_excl);
                    }
                } else if !tainted_acc.is_none() {
                    changed |= update_fact(
                        &mut facts,
                        phi.value,
                        ValFact::Tainted {
                            origin: tainted_acc,
                        },
                    );
                }
                if matches!(phi.reg, Reg::V(_)) {
                    let mut merged_lanes: Option<BTreeMap<u32, ValFact>> = None;
                    let mut all_have = true;
                    for (&pr, &arg) in ir.blocks[b].preds.iter().zip(&phi.args) {
                        if ir.rpo[pr] == usize::MAX || arg.0 == u32::MAX {
                            continue;
                        }
                        let Some(arg_map) = lane_spills.get(&arg) else {
                            all_have = false;
                            break;
                        };
                        merged_lanes = Some(match merged_lanes {
                            None => arg_map.clone(),
                            Some(prev) => {
                                let mut next = BTreeMap::new();
                                for (lane, pf) in &prev {
                                    if let Some(af) = arg_map.get(lane) {
                                        let joined = ValFact::join(pf, af, phi.value);
                                        if joined.hit_origin().is_none()
                                            && !matches!(joined, ValFact::Tainted { .. })
                                        {
                                            next.insert(*lane, joined);
                                        }
                                    }
                                }
                                next
                            }
                        });
                    }
                    if all_have
                        && let Some(ml) = merged_lanes
                        && !ml.is_empty()
                        && lane_spills.get(&phi.value) != Some(&ml)
                    {
                        lane_spills.insert(phi.value, ml);
                        changed = true;
                    }
                }
            }

            for (ii, inst) in ir.blocks[b].insts.iter().enumerate() {
                let site = (b, ii);
                let name = inst.name();

                if name.starts_with("global_load_") {
                    if name == "global_load_dword"
                        && let Fields::Flat {
                            addr: Some(addr_op),
                            offset: inst_off,
                            ..
                        } = &inst.fields
                        && let Some(addr_lo) = read_op_word(inst, addr_op, 0)
                        && let Some((resolved, fact)) =
                            lookup_fact(ir, ex, &facts, addr_lo, site, meets)
                        && let ClassifiedLoad::BlasBaseDead(origin, sentinel) =
                            classify_load(name, &fact, *inst_off)
                        && let Some(w) = primary_write(inst)
                    {
                        blas_base_loads.insert(site, (origin.clone(), sentinel));
                        changed |= update_fact(
                            &mut facts,
                            w,
                            ValFact::BlasBase { origin, sentinel },
                        );
                        if let Some(ec) = excluded_arms.get(&resolved).cloned() {
                            changed |= add_excluded(&mut excluded_arms, w, &ec);
                        }
                    }
                    continue;
                }

                if name == "v_writelane_b32"
                    && let Fields::Valu(val) = &inst.fields
                    && let Some(Operand::Vector { reg: vreg, .. }) = val.dst
                    && val.src.len() >= 2
                    && let Some(w) = primary_write(inst)
                {
                    let mut map = inst
                        .old_dst(Reg::V(vreg))
                        .and_then(|ov| lane_spills.get(&ov))
                        .cloned()
                        .unwrap_or_default();
                    if let Some(lane) = const_u32(&val.src[1]) {
                        if let Some(src_v) = read_op(inst, &val.src[0])
                            && let Some((_, f)) = lookup_fact(ir, ex, &facts, src_v, site, meets)
                            && f.hit_origin().is_none()
                        {
                            map.insert(lane, f);
                        } else {
                            map.remove(&lane);
                        }
                    } else {
                        map.clear();
                    }
                    if !map.is_empty() && lane_spills.get(&w) != Some(&map) {
                        lane_spills.insert(w, map);
                        changed = true;
                    }
                }

                if name == "v_readlane_b32"
                    && let Fields::Valu(val) = &inst.fields
                    && val.src.len() >= 2
                    && let Some(w) = primary_write(inst)
                {
                    if let Some(src_v) = read_op(inst, &val.src[0]) {
                        if let Some(lane) = const_u32(&val.src[1])
                            && let Some(spilled) =
                                lane_spills.get(&src_v).and_then(|m| m.get(&lane)).cloned()
                        {
                            changed |= update_fact(&mut facts, w, spilled);
                            continue;
                        }
                        if let Some((resolved, f)) =
                            lookup_fact(ir, ex, &facts, src_v, site, meets)
                        {
                            changed |= update_fact(&mut facts, w, f);
                            if let Some(ec) = excluded_arms.get(&resolved).cloned() {
                                changed |= add_excluded(&mut excluded_arms, w, &ec);
                            }
                        }
                    }
                    continue;
                }

                if matches!(name, "v_mul_u32_u24" | "v_mul_lo_u32")
                    && let Fields::Valu(val) = &inst.fields
                    && val.src.len() >= 2
                    && (const_u32(&val.src[0]) == Some(12) || const_u32(&val.src[1]) == Some(12))
                    && let Some(w) = primary_write(inst)
                {
                    changed |= update_fact(&mut facts, w, ValFact::Mul12);
                    continue;
                }

                if name == "v_lshl_add_u32"
                    && let Fields::Valu(val) = &inst.fields
                    && val.src.len() >= 3
                    && const_u32(&val.src[1]) == Some(2)
                    && const_u32(&val.src[2]) == Some(52)
                    && let Some(w) = primary_write(inst)
                {
                    changed |= update_fact(&mut facts, w, ValFact::PrimIdSubtriOff);
                    continue;
                }

                if let Some((src_op, dst_reg0, is_scalar)) = match (name, &inst.fields) {
                    ("v_lshrrev_b64" | "v_lshlrev_b64", Fields::Valu(val))
                        if val.src.len() >= 2 && const_u32(&val.src[0]) == Some(0) =>
                    {
                        if let Some(Operand::Vector { reg, .. }) = val.dst {
                            Some((&val.src[1], reg, false))
                        } else {
                            None
                        }
                    }
                    (
                        "s_lshr_b64" | "s_lshl_b64",
                        Fields::Sop {
                            src,
                            dst: Some(Operand::Scalar { code, .. }),
                            ..
                        },
                    ) if src.len() >= 2 && const_u32(&src[1]) == Some(0) => {
                        Some((&src[0], *code, true))
                    }
                    (
                        "s_mov_b64",
                        Fields::Sop {
                            src,
                            dst: Some(Operand::Scalar { code, .. }),
                            ..
                        },
                    ) if src.len() == 1 => Some((&src[0], *code, true)),
                    _ => None,
                } {
                    for word in 0..2u8 {
                        let dst_reg = if is_scalar {
                            Reg::S(dst_reg0.saturating_add(word))
                        } else {
                            Reg::V(dst_reg0.saturating_add(word))
                        };
                        if let Some(s) = read_op_word(inst, src_op, word)
                            && let Some(w) = inst.write(dst_reg)
                            && let Some((resolved, f)) =
                                lookup_fact(ir, ex, &facts, s, site, meets)
                        {
                            changed |= update_fact(&mut facts, w, f);
                            if let Some(ec) = excluded_arms.get(&resolved).cloned() {
                                changed |= add_excluded(&mut excluded_arms, w, &ec);
                            }
                        }
                    }
                    continue;
                }

                let produced: Option<(Value, ValFact, [Option<Value>; 2])> = transfer_inst(
                    ir,
                    ex,
                    inst,
                    site,
                    &facts,
                    meets,
                );

                if let Some((dst, f, resolved_srcs)) = produced {
                    changed |= update_fact(&mut facts, dst, f);
                    let mut prop_excl: Vec<Bool> = Vec::new();
                    for rv in resolved_srcs.into_iter().flatten() {
                        if let Some(ec) = excluded_arms.get(&rv) {
                            for &c in ec {
                                if !prop_excl.contains(&c) {
                                    prop_excl.push(c);
                                }
                            }
                        }
                    }
                    if !prop_excl.is_empty() {
                        changed |= add_excluded(&mut excluded_arms, dst, &prop_excl);
                    }
                    continue;
                }

                if !name.starts_with("v_cmp_")
                    && !name.starts_with("v_cmpx_")
                    && !name.starts_with("s_cmp_")
                {
                    let mut acc = HitOrigin::None;
                    if name == "v_cndmask_b32" {
                        if let Fields::Valu(val) = &inst.fields {
                            for op in val.src.iter().take(2) {
                                if let Some(rv) = read_op(inst, op)
                                    && let Some((_, f)) =
                                        lookup_fact(ir, ex, &facts, rv, site, meets)
                                {
                                    acc = acc.join(&f.hit_origin());
                                }
                            }
                        }
                    } else {
                        for &(rr, rv) in &inst.reads {
                            if !matches!(rr, Reg::Scc)
                                && !matches!(rr, Reg::S(c) if c == EXEC || c == EXEC + 1)
                                && let Some((_, f)) =
                                    lookup_fact(ir, ex, &facts, rv, site, meets)
                            {
                                acc = acc.join(&f.hit_origin());
                            }
                        }
                    }
                    if !acc.is_none() {
                        for &(wr, wv) in &inst.writes {
                            if matches!(wr, Reg::V(_))
                                || matches!(wr, Reg::S(c) if c != EXEC && c != EXEC + 1)
                            {
                                changed |= update_fact(
                                    &mut facts,
                                    wv,
                                    ValFact::Tainted {
                                        origin: acc.clone(),
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }

        if !changed {
            break;
        }
    }

    DataflowResult {
        facts,
        blas_base_loads,
        excluded_arms,
    }
}

fn excluded_arms_unsat_at_load(
    ex: &ExecInfo,
    excluded_arms: &HashMap<Value, Vec<Bool>>,
    v: Value,
    load_site: Site,
    meets: &mut Meets,
) -> bool {
    let Some(conds) = excluded_arms.get(&v) else {
        return true;
    };
    let lc = ex.make_load_cond(load_site);
    for &excl_b in conds {
        let mut c = lc.clone();
        c.push((excl_b, true));
        if ex.bdd.sat_cached(&c, meets) {
            return false;
        }
    }
    true
}

fn transfer_inst(
    ir: &SsaProg,
    ex: &ExecInfo,
    inst: &SsaInst,
    site: Site,
    facts: &HashMap<Value, ValFact>,
    meets: &mut Meets,
) -> Option<(Value, ValFact, [Option<Value>; 2])> {
    let name = inst.name();
    let get = |v: Value, meets: &mut Meets| lookup_fact(ir, ex, facts, v, site, meets);

    match (name, &inst.fields) {
        ("v_mov_b32" | "v_readfirstlane_b32", Fields::Valu(val)) if !val.src.is_empty() => {
            let s = read_op(inst, &val.src[0])?;
            let w = primary_write(inst)?;
            return get(s, meets).map(|(rs, f)| (w, f, [Some(rs), None]));
        }
        ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
            let s = read_op(inst, &src[0])?;
            let w = primary_write(inst)?;
            return get(s, meets).map(|(rs, f)| (w, f, [Some(rs), None]));
        }
        ("v_lshrrev_b32" | "v_lshlrev_b32", Fields::Valu(val))
            if val.src.len() >= 2 && const_u32(&val.src[0]) == Some(0) =>
        {
            let s = read_op(inst, &val.src[1])?;
            let w = primary_write(inst)?;
            return get(s, meets).map(|(rs, f)| (w, f, [Some(rs), None]));
        }
        ("s_lshr_b32" | "s_lshl_b32", Fields::Sop { src, .. })
            if src.len() >= 2 && const_u32(&src[1]) == Some(0) =>
        {
            let s = read_op(inst, &src[0])?;
            let w = primary_write(inst)?;
            return get(s, meets).map(|(rs, f)| (w, f, [Some(rs), None]));
        }
        ("v_and_b32", Fields::Valu(val)) if val.src.len() >= 2 => {
            for (c_idx, v_idx) in [(0, 1), (1, 0)] {
                if let Some(mask) = const_u32(&val.src[c_idx])
                    && let Some(s) = read_op(inst, &val.src[v_idx])
                    && let Some((rs, f)) = get(s, meets)
                {
                    if mask == u32::MAX {
                        let w = primary_write(inst)?;
                        return Some((w, f, [Some(rs), None]));
                    }
                    if mask == 0xffff_ff00
                        && matches!(f, ValFact::TlasLo { off: 0, .. })
                    {
                        let w = primary_write(inst)?;
                        return Some((w, f, [Some(rs), None]));
                    }
                }
            }
        }
        ("s_and_b32", Fields::Sop { src, .. }) if src.len() >= 2 => {
            for (c_idx, v_idx) in [(0, 1), (1, 0)] {
                if let Some(mask) = const_u32(&src[c_idx])
                    && let Some(s) = read_op(inst, &src[v_idx])
                    && let Some((rs, f)) = get(s, meets)
                {
                    if mask == u32::MAX {
                        let w = primary_write(inst)?;
                        return Some((w, f, [Some(rs), None]));
                    }
                    if mask == 0xffff_ff00
                        && matches!(f, ValFact::TlasLo { off: 0, .. })
                    {
                        let w = primary_write(inst)?;
                        return Some((w, f, [Some(rs), None]));
                    }
                }
            }
        }
        ("v_cndmask_b32", Fields::Valu(val)) if val.src.len() >= 2 => {
            let w = primary_write(inst)?;
            let r0 = read_op(inst, &val.src[0]).and_then(|s| get(s, meets));
            let r1 = read_op(inst, &val.src[1]).and_then(|s| get(s, meets));
            let c0 = const_u32(&val.src[0]);
            let c1 = const_u32(&val.src[1]);
            if let Some((rs1, ValFact::PrimIdSubtriOff)) = &r1
                && c0 == Some(52)
            {
                return Some((w, ValFact::PrimIdSubtriOff, [Some(*rs1), None]));
            }
            if let Some((rs0, ValFact::PrimIdSubtriOff)) = &r0
                && c1 == Some(52)
            {
                return Some((w, ValFact::PrimIdSubtriOff, [Some(*rs0), None]));
            }
            let is_zero0 = c0 == Some(0)
                || read_op(inst, &val.src[0]).and_then(|v| ir.const_val(v)) == Some(0);
            let is_zero1 = c1 == Some(0)
                || read_op(inst, &val.src[1]).and_then(|v| ir.const_val(v)) == Some(0);
            match (r0, r1) {
                (Some((rs0, a)), Some((rs1, b))) => {
                    return Some((w, ValFact::join(&a, &b, w), [Some(rs0), Some(rs1)]));
                }
                (Some((rs0, a)), None) if is_zero1 || a.hit_origin().is_none() => {
                    return Some((w, a, [Some(rs0), None]));
                }
                (None, Some((rs1, b))) if is_zero0 || b.hit_origin().is_none() => {
                    return Some((w, b, [Some(rs1), None]));
                }
                _ => {}
            }
            return None;
        }
        _ => {}
    }

    match (name, &inst.fields) {
        ("v_lshrrev_b32", Fields::Valu(val))
            if val.src.len() >= 2 && const_u32(&val.src[0]) == Some(3) =>
        {
            let s = read_op(inst, &val.src[1])?;
            let w = primary_write(inst)?;
            let (rs, f) = get(s, meets)?;
            return match f {
                ValFact::InstPtr { origin, sentinel } => {
                    Some((w, ValFact::InstNodeIdx { origin, sentinel }, [Some(rs), None]))
                }
                ValFact::TriPtr { origin } => {
                    Some((w, ValFact::TriNodeIdx { origin }, [Some(rs), None]))
                }
                _ => None,
            };
        }
        ("s_lshr_b32", Fields::Sop { src, .. })
            if src.len() >= 2 && const_u32(&src[1]) == Some(3) =>
        {
            let s = read_op(inst, &src[0])?;
            let w = primary_write(inst)?;
            let (rs, f) = get(s, meets)?;
            return match f {
                ValFact::InstPtr { origin, sentinel } => {
                    Some((w, ValFact::InstNodeIdx { origin, sentinel }, [Some(rs), None]))
                }
                ValFact::TriPtr { origin } => {
                    Some((w, ValFact::TriNodeIdx { origin }, [Some(rs), None]))
                }
                _ => None,
            };
        }
        _ => {}
    }

    match (name, &inst.fields) {
        ("v_lshlrev_b64", Fields::Valu(val)) if val.src.len() >= 2 => {
            let sh = const_u32(&val.src[0])?;
            let s = read_op_word(inst, &val.src[1], 0)?;
            let Operand::Vector { reg, .. } = val.dst? else {
                return None;
            };
            let w = inst.write(Reg::V(reg))?;
            let (rs, f) = get(s, meets)?;
            return match (sh, f) {
                (6, ValFact::InstNodeIdx { origin, sentinel }) => Some((
                    w,
                    ValFact::InstNodeByteOff { origin, sentinel },
                    [Some(rs), None],
                )),
                (6, ValFact::TriNodeIdx { origin }) => {
                    Some((w, ValFact::TriNodeByteOff { origin }, [Some(rs), None]))
                }
                (8, ValFact::TlasShr8Lo { queries }) => {
                    Some((w, ValFact::TlasLo { queries, off: 0 }, [Some(rs), None]))
                }
                (8, ValFact::BlasBase { origin, sentinel }) => Some((
                    w,
                    ValFact::BlasAddr {
                        origin,
                        sentinel,
                        off: 0,
                    },
                    [Some(rs), None],
                )),
                _ => None,
            };
        }
        (
            "s_lshl_b64",
            Fields::Sop {
                src,
                dst: Some(Operand::Scalar { code, .. }),
                ..
            },
        ) if src.len() >= 2 => {
            let sh = const_u32(&src[1])?;
            let s = read_op_word(inst, &src[0], 0)?;
            let w = inst.write(Reg::S(*code))?;
            let (rs, f) = get(s, meets)?;
            return match (sh, f) {
                (6, ValFact::InstNodeIdx { origin, sentinel }) => Some((
                    w,
                    ValFact::InstNodeByteOff { origin, sentinel },
                    [Some(rs), None],
                )),
                (6, ValFact::TriNodeIdx { origin }) => {
                    Some((w, ValFact::TriNodeByteOff { origin }, [Some(rs), None]))
                }
                (8, ValFact::TlasShr8Lo { queries }) => {
                    Some((w, ValFact::TlasLo { queries, off: 0 }, [Some(rs), None]))
                }
                (8, ValFact::BlasBase { origin, sentinel }) => Some((
                    w,
                    ValFact::BlasAddr {
                        origin,
                        sentinel,
                        off: 0,
                    },
                    [Some(rs), None],
                )),
                _ => None,
            };
        }
        _ => {}
    }

    if let Some((base_v, k)) = peel_const_byte_offset_step(inst)
        && let Some((rs, f)) = get(base_v, meets)
        && let Some(next) = f.add_const_off(k)
        && let Some(w) = primary_write(inst)
    {
        return Some((w, next, [Some(rs), None]));
    }

    let pair = match (name, &inst.fields) {
        ("v_add_co_u32" | "v_add_nc_u32", Fields::Valu(val)) if val.src.len() >= 2 => {
            read_op(inst, &val.src[0]).zip(read_op(inst, &val.src[1]))
        }
        ("s_add_u32", Fields::Sop { src, .. }) if src.len() >= 2 => {
            read_op(inst, &src[0]).zip(read_op(inst, &src[1]))
        }
        _ => None,
    };
    if let Some((a, b)) = pair
        && let Some(w) = primary_write(inst)
    {
        let ra = get(a, meets);
        let rb = get(b, meets);
        let srcs = [ra.as_ref().map(|(v, _)| *v), rb.as_ref().map(|(v, _)| *v)];
        let fa = ra.as_ref().map(|(_, f)| f);
        let fb = rb.as_ref().map(|(_, f)| f);
        for (x, y) in [(fa, fb), (fb, fa)] {
            match (x, y) {
                (
                    Some(ValFact::TlasLo { queries, off }),
                    Some(ValFact::InstNodeByteOff { origin, sentinel }),
                ) if origin.intersects(queries) => {
                    return Some((
                        w,
                        ValFact::InstAddr {
                            origin: origin.clone(),
                            sentinel: *sentinel,
                            off: *off,
                        },
                        srcs,
                    ));
                }
                (
                    Some(ValFact::BlasAddr {
                        origin: ob,
                        sentinel,
                        off,
                    }),
                    Some(ValFact::TriNodeByteOff { origin: ot }),
                ) => {
                    let joined = ob.join(ot);
                    let eff_sentinel =
                        if joined != *ob && matches!(joined, HitOrigin::Multi(_)) {
                            None
                        } else {
                            *sentinel
                        };
                    return Some((
                        w,
                        ValFact::TriAddr {
                            origin: joined,
                            sentinel: eff_sentinel,
                            off: TriNodeOff::Fixed(*off),
                        },
                        srcs,
                    ));
                }
                (
                    Some(ValFact::TriNodeByteOff { origin }),
                    Some(ValFact::PrimIdSubtriOff),
                ) => {
                    return Some((
                        w,
                        ValFact::TriNodePrimIdOff {
                            origin: origin.clone(),
                        },
                        srcs,
                    ));
                }
                (
                    Some(ValFact::BlasAddr {
                        origin: ob,
                        sentinel,
                        off: 0,
                    }),
                    Some(ValFact::TriNodePrimIdOff { origin: ot }),
                ) => {
                    let joined = ob.join(ot);
                    let eff_sentinel =
                        if joined != *ob && matches!(joined, HitOrigin::Multi(_)) {
                            None
                        } else {
                            *sentinel
                        };
                    return Some((
                        w,
                        ValFact::TriAddr {
                            origin: joined,
                            sentinel: eff_sentinel,
                            off: TriNodeOff::PrimIdDynamic,
                        },
                        srcs,
                    ));
                }
                (
                    Some(ValFact::TriAddr {
                        origin,
                        sentinel,
                        off: TriNodeOff::Fixed(0),
                    }),
                    Some(ValFact::Mul12),
                ) => {
                    return Some((
                        w,
                        ValFact::TriAddr {
                            origin: origin.clone(),
                            sentinel: *sentinel,
                            off: TriNodeOff::VertexDynamic,
                        },
                        srcs,
                    ));
                }
                _ => {}
            }
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn find_candidate_attr_loads(
    ir: &SsaProg,
    ex: &ExecInfo,
    cb_sites: &[Site],
    cb_blocks: &HashSet<usize>,
    tlas: &TlasInfo,
    cand_inst_roots: &HashSet<Value>,
    cand_tri_roots: &HashSet<Value>,
    attr_loads: &mut Vec<(Site, AttrLoad)>,
    dead_sites: &mut Vec<Site>,
    meets: &mut Meets,
) -> Result<(), String> {
    if cand_inst_roots.is_empty() || cb_sites.is_empty() {
        return Ok(());
    }
    let mut seeds: HashMap<Value, ValFact> = HashMap::new();
    let q0_set: BTreeSet<usize> = [0].into_iter().collect();
    for &v in &tlas.tlas_shr8_lo_vals {
        seeds.insert(
            v,
            ValFact::TlasShr8Lo {
                queries: q0_set.clone(),
            },
        );
    }
    for &v in &tlas.tlas_lo_vals {
        seeds.insert(
            v,
            ValFact::TlasLo {
                queries: q0_set.clone(),
                off: 0,
            },
        );
    }
    for &v in cand_inst_roots {
        seeds.insert(
            v,
            ValFact::InstPtr {
                origin: HitOrigin::Single(0),
                sentinel: Some(v),
            },
        );
    }
    for &v in cand_tri_roots {
        seeds.insert(
            v,
            ValFact::TriPtr {
                origin: HitOrigin::Single(0),
            },
        );
    }

    let all_blocks: HashSet<usize> = (0..ir.blocks.len()).collect();
    let df = run_attr_dataflow(ir, ex, &all_blocks, seeds, meets);
    let mut handled: HashSet<Site> = HashSet::new();
    let mut vertex_loads_by_block: BTreeMap<usize, Vec<Site>> = BTreeMap::new();

    for &site in cb_sites {
        let inst = ir.inst(site);
        if !inst.name().starts_with("global_load_") {
            continue;
        }
        let Fields::Flat {
            addr: Some(addr_op),
            offset: inst_off,
            ..
        } = &inst.fields
        else {
            continue;
        };
        let Some(addr_lo) = read_op_word(inst, addr_op, 0) else {
            continue;
        };
        let Some((resolved_lo, fact)) = lookup_fact(ir, ex, &df.facts, addr_lo, site, meets)
        else {
            continue;
        };
        if !fact.hit_origin().is_none()
            && !excluded_arms_unsat_at_load(ex, &df.excluded_arms, resolved_lo, site, meets)
        {
            return Err(format!(
                "one-sided PHI non-zero arm reaches callback load {} at B{}:{} ({:#x})",
                inst.name(),
                site.0,
                site.1,
                inst.offset
            ));
        }
        match classify_load(inst.name(), &fact, *inst_off) {
            ClassifiedLoad::Attr(kind, _, _) => {
                attr_loads.push((
                    site,
                    AttrLoad {
                        source: AttrSource::Single(0),
                        candidate: true,
                        kind,
                    },
                ));
                handled.insert(site);
            }
            ClassifiedLoad::BlasBaseDead(_, _) => {
                dead_sites.push(site);
                handled.insert(site);
            }
            ClassifiedLoad::TriVertex(_, _) => {
                vertex_loads_by_block.entry(site.0).or_default().push(site);
                handled.insert(site);
            }
            ClassifiedLoad::NotHit => {}
            ClassifiedLoad::Unsupported(msg) => return Err(msg),
        }
    }

    for (_, v_sites) in vertex_loads_by_block {
        if v_sites.len() != 3 {
            return Err(format!(
                "expected 3 BLAS vertex loads in callback block B{}, found {}",
                v_sites[0].0,
                v_sites.len()
            ));
        }
        let roles = classify_tri_vertex_loads(ir, [v_sites[0], v_sites[1], v_sites[2]], cb_blocks);
        for (site, role) in v_sites.into_iter().zip(roles) {
            attr_loads.push((
                site,
                AttrLoad {
                    source: AttrSource::Single(0),
                    candidate: true,
                    kind: AttrKind::TriVertex(role),
                },
            ));
        }
    }

    for &site in cb_sites {
        if handled.contains(&site) {
            continue;
        }
        let inst = ir.inst(site);
        if !inst.name().starts_with("global_load_") {
            continue;
        }
        if let Fields::Flat {
            addr: Some(addr_op),
            ..
        } = &inst.fields
            && let Some(addr_lo) = read_op_word(inst, addr_op, 0)
            && let Some((_, fact)) = lookup_fact(ir, ex, &df.facts, addr_lo, site, meets)
            && !fact.hit_origin().is_none()
        {
            return Err(format!(
                "unhandled hit-derived callback load {} at B{}:{} ({:#x}) fact={fact:?}",
                inst.name(),
                site.0,
                site.1,
                inst.offset
            ));
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_post_loop_attr_loads(
    ir: &SsaProg,
    ex: &ExecInfo,
    surviving: &[SurvivingMeta],
    all_lifted_blocks: &HashSet<usize>,
    plan: &mut Plan,
    raw_dead_sites: &mut HashMap<Site, u32>,
    raw_attr_loads: &mut HashMap<Site, AttrLoad>,
    meets: &mut Meets,
) -> Vec<(usize, usize, String)> {
    let mut seeds: HashMap<Value, ValFact> = HashMap::new();
    let seed_fact = |seeds: &mut HashMap<Value, ValFact>, v: Value, f: ValFact| {
        if let Some(prev) = seeds.get(&v) {
            let joined = ValFact::join(prev, &f, v);
            seeds.insert(v, joined);
        } else {
            seeds.insert(v, f);
        }
    };

    for (qidx, meta) in surviving.iter().enumerate() {
        let qset: BTreeSet<usize> = [qidx].into_iter().collect();
        for &v in &meta.tlas_shr8_lo_vals {
            seed_fact(
                &mut seeds,
                v,
                ValFact::TlasShr8Lo {
                    queries: qset.clone(),
                },
            );
        }
        for &v in &meta.tlas_lo_vals {
            seed_fact(
                &mut seeds,
                v,
                ValFact::TlasLo {
                    queries: qset.clone(),
                    off: 0,
                },
            );
        }
        for &v in &meta.committed_inst_vals {
            seed_fact(
                &mut seeds,
                v,
                ValFact::InstPtr {
                    origin: HitOrigin::Single(qidx),
                    sentinel: Some(v),
                },
            );
        }
        for &v in &meta.committed_tri_vals {
            seed_fact(
                &mut seeds,
                v,
                ValFact::TriPtr {
                    origin: HitOrigin::Single(qidx),
                },
            );
        }
    }

    let post_blocks: HashSet<usize> = (0..ir.blocks.len())
        .filter(|b| !all_lifted_blocks.contains(b))
        .collect();

    let df = run_attr_dataflow(ir, ex, &post_blocks, seeds, meets);

    let mut merge_index: HashMap<(usize, u8, Vec<usize>), usize> = HashMap::new();
    let mut resolve_source = |origin: &HitOrigin,
                              sentinel: Option<Value>,
                              use_block: usize,
                              plan: &mut Plan|
     -> Result<AttrSource, String> {
        match origin {
            HitOrigin::Single(q) => Ok(AttrSource::Single(*q)),
            HitOrigin::Multi(qs) => {
                let sv = sentinel.ok_or_else(|| {
                    format!("merged hit load (queries={qs:?}) has no sentinel value")
                })?;
                let (snap_block, inst_reg) = if let Some(&(pb, _)) = ir.def_phi.get(&sv) {
                    let Reg::V(r) = ir.val_reg(sv) else {
                        return Err(format!(
                            "merged hit sentinel {:?} at B{pb} is not a VGPR",
                            ir.val_reg(sv)
                        ));
                    };
                    if !ir.dominates(pb, use_block) {
                        return Err(format!(
                            "merged hit sentinel block B{pb} does not dominate load block B{use_block}"
                        ));
                    }
                    (pb, r)
                } else {
                    return Err(format!(
                        "merged hit sentinel Value({}) is not a block-entry PHI (queries={qs:?})",
                        sv.0
                    ));
                };
                let queries: Vec<usize> = qs.iter().copied().collect();
                let key = (snap_block, inst_reg, queries.clone());
                let midx = *merge_index.entry(key).or_insert_with(|| {
                    let id = plan.merged_queries.len();
                    plan.merged_queries.push(MergedQuery { inst_reg, queries });
                    plan.merged_by_block.entry(snap_block).or_default().push(id);
                    id
                });
                Ok(AttrSource::Merged(midx))
            }
            HitOrigin::None => Err("hit load has HitOrigin::None".into()),
        }
    };

    let mut vertex_loads_by_block: BTreeMap<usize, Vec<(Site, AttrSource)>> = BTreeMap::new();
    let mut unrewritten: Vec<(usize, usize, String)> = Vec::new();

    for &b in &ir.rpo_order {
        if all_lifted_blocks.contains(&b) {
            continue;
        }
        for (ii, inst) in ir.blocks[b].insts.iter().enumerate() {
            let site = (b, ii);
            if !inst.name().starts_with("global_load_")
                || raw_attr_loads.contains_key(&site)
                || raw_dead_sites.contains_key(&site)
            {
                continue;
            }
            let Fields::Flat {
                addr: Some(addr_op),
                offset: inst_off,
                ..
            } = &inst.fields
            else {
                continue;
            };
            let Some(addr_lo) = read_op_word(inst, addr_op, 0) else {
                continue;
            };
            let fact = lookup_fact(ir, ex, &df.facts, addr_lo, site, meets);

            if let Some((resolved_lo, ref f)) = fact {
                let origin = f.hit_origin();
                if origin.is_none() {
                    continue;
                }
                if !excluded_arms_unsat_at_load(ex, &df.excluded_arms, resolved_lo, site, meets) {
                    unrewritten.push((
                        b,
                        inst.offset,
                        format!(
                            "B{b}({:#x}): {} (one-sided PHI non-zero arm reachable at load, queries={:?})",
                            inst.offset,
                            inst.name(),
                            origin.to_vec()
                        ),
                    ));
                    continue;
                }
                match classify_load(inst.name(), f, *inst_off) {
                    ClassifiedLoad::Attr(kind, arm_origin, arm_sentinel) => {
                        match resolve_source(&arm_origin, arm_sentinel, b, plan) {
                            Ok(source) => {
                                raw_attr_loads.insert(
                                    site,
                                    AttrLoad {
                                        source,
                                        candidate: false,
                                        kind,
                                    },
                                );
                            }
                            Err(reason) => {
                                unrewritten.push((
                                    b,
                                    inst.offset,
                                    format!(
                                        "B{b}({:#x}): {} ({reason})",
                                        inst.offset,
                                        inst.name()
                                    ),
                                ));
                            }
                        }
                    }
                    ClassifiedLoad::BlasBaseDead(_, _) => {
                        raw_dead_sites.insert(site, 0);
                    }
                    ClassifiedLoad::TriVertex(arm_origin, arm_sentinel) => {
                        match resolve_source(&arm_origin, arm_sentinel, b, plan) {
                            Ok(source) => {
                                vertex_loads_by_block
                                    .entry(b)
                                    .or_default()
                                    .push((site, source));
                            }
                            Err(reason) => {
                                unrewritten.push((
                                    b,
                                    inst.offset,
                                    format!(
                                        "B{b}({:#x}): {} ({reason})",
                                        inst.offset,
                                        inst.name()
                                    ),
                                ));
                            }
                        }
                    }
                    ClassifiedLoad::NotHit => {
                        unrewritten.push((
                            b,
                            inst.offset,
                            format!(
                                "B{b}({:#x}): {} (queries={:?}, fact={f:?})",
                                inst.offset,
                                inst.name(),
                                origin.to_vec()
                            ),
                        ));
                    }
                    ClassifiedLoad::Unsupported(reason) => {
                        unrewritten.push((
                            b,
                            inst.offset,
                            format!(
                                "B{b}({:#x}): {} ({reason}, queries={:?})",
                                inst.offset,
                                inst.name(),
                                origin.to_vec()
                            ),
                        ));
                    }
                }
            } else if let Some(addr_hi) = read_op_word(inst, addr_op, 1)
                && let Some((_, hi_fact)) = lookup_fact(ir, ex, &df.facts, addr_hi, site, meets)
                && !hi_fact.hit_origin().is_none()
            {
                unrewritten.push((
                    b,
                    inst.offset,
                    format!(
                        "B{b}({:#x}): {} (hi-word hit taint, queries={:?})",
                        inst.offset,
                        inst.name(),
                        hi_fact.hit_origin().to_vec()
                    ),
                ));
            }
        }
    }

    for (b, v_entries) in vertex_loads_by_block {
        if v_entries.len() != 3 {
            let found = v_entries.len();
            for (site, _) in v_entries {
                let inst = ir.inst(site);
                unrewritten.push((
                    b,
                    inst.offset,
                    format!(
                        "B{b}({:#x}): expected 3 BLAS vertex loads in block, found {found}",
                        inst.offset,
                    ),
                ));
            }
            continue;
        }
        let sites = [v_entries[0].0, v_entries[1].0, v_entries[2].0];
        let roles = classify_tri_vertex_loads(ir, sites, &post_blocks);
        for ((site, source), role) in v_entries.into_iter().zip(roles) {
            raw_attr_loads.insert(
                site,
                AttrLoad {
                    source,
                    candidate: false,
                    kind: AttrKind::TriVertex(role),
                },
            );
        }
    }

    for site in df.blas_base_loads.keys() {
        raw_dead_sites.entry(*site).or_insert(0);
    }

    unrewritten
}

enum ClassifiedLoad {
    Attr(AttrKind, HitOrigin, Option<Value>),
    BlasBaseDead(HitOrigin, Option<Value>),
    TriVertex(HitOrigin, Option<Value>),
    NotHit,
    Unsupported(String),
}

fn classify_load(op: &str, fact: &ValFact, inst_off: i16) -> ClassifiedLoad {
    if inst_off < 0 {
        return if fact.hit_origin().is_none() {
            ClassifiedLoad::NotHit
        } else {
            ClassifiedLoad::Unsupported(format!("negative load offset {inst_off} on {op}"))
        };
    }
    let inst_off_u32 = inst_off as u32;
    match fact {
        ValFact::InstAddr {
            origin,
            sentinel,
            off,
        } => {
            let byte_off = off.saturating_add(inst_off_u32);
            match (op, byte_off) {
                ("global_load_dword", 48) => {
                    ClassifiedLoad::Attr(AttrKind::InstanceId, origin.clone(), *sentinel)
                }
                ("global_load_dword", 52) => {
                    ClassifiedLoad::Attr(AttrKind::InstanceContribution, origin.clone(), *sentinel)
                }
                ("global_load_dword", 112) => {
                    ClassifiedLoad::Attr(AttrKind::InstanceIndex, origin.clone(), *sentinel)
                }
                ("global_load_dword", 60) => {
                    ClassifiedLoad::BlasBaseDead(origin.clone(), *sentinel)
                }
                ("global_load_dwordx4" | "global_load_dwordx3", 0) => {
                    ClassifiedLoad::Attr(AttrKind::ObjToWorldRow(0), origin.clone(), *sentinel)
                }
                ("global_load_dwordx4" | "global_load_dwordx3", 16) => {
                    ClassifiedLoad::Attr(AttrKind::ObjToWorldRow(1), origin.clone(), *sentinel)
                }
                ("global_load_dwordx4" | "global_load_dwordx3", 32) => {
                    ClassifiedLoad::Attr(AttrKind::ObjToWorldRow(2), origin.clone(), *sentinel)
                }
                _ => ClassifiedLoad::Unsupported(format!(
                    "unsupported instance node load {op} at offset {byte_off}"
                )),
            }
        }
        ValFact::BlasAddr {
            origin,
            sentinel,
            off,
        } => {
            let byte_off = off.saturating_add(inst_off_u32);
            match (op, byte_off) {
                ("global_load_dword", 60) => ClassifiedLoad::Attr(
                    AttrKind::ConstU32(0x00ff_ffff),
                    origin.clone(),
                    *sentinel,
                ),
                _ => ClassifiedLoad::Unsupported(format!(
                    "unsupported BLAS header load {op} at offset {byte_off}"
                )),
            }
        }
        ValFact::TriAddr {
            origin,
            sentinel,
            off,
        } => {
            let eff_off = match *off {
                TriNodeOff::Fixed(o) => TriNodeOff::Fixed(o.saturating_add(inst_off_u32)),
                other => other,
            };
            match (op, eff_off) {
                ("global_load_dword", TriNodeOff::Fixed(48)) => {
                    ClassifiedLoad::Attr(AttrKind::GeometryIndexShl8, origin.clone(), *sentinel)
                }
                ("global_load_dword", TriNodeOff::Fixed(52) | TriNodeOff::PrimIdDynamic) => {
                    ClassifiedLoad::Attr(AttrKind::PrimitiveIndex, origin.clone(), *sentinel)
                }
                ("global_load_dword", TriNodeOff::Fixed(60)) => ClassifiedLoad::Attr(
                    AttrKind::ConstU32(0x0404_0404),
                    origin.clone(),
                    *sentinel,
                ),
                ("global_load_dwordx3", TriNodeOff::VertexDynamic) => {
                    ClassifiedLoad::TriVertex(origin.clone(), *sentinel)
                }
                _ => ClassifiedLoad::Unsupported(format!(
                    "unsupported BLAS triangle node load {op} at {eff_off:?}"
                )),
            }
        }
        ValFact::Union(items) => {
            let mut matched: Option<ClassifiedLoad> = None;
            for item in items {
                let c = classify_load(op, item, inst_off);
                match &c {
                    ClassifiedLoad::Attr(_, _, _)
                    | ClassifiedLoad::BlasBaseDead(_, _)
                    | ClassifiedLoad::TriVertex(_, _) => {
                        if matched.is_some() {
                            return ClassifiedLoad::Unsupported(format!(
                                "ambiguous union load {op} at +{inst_off}"
                            ));
                        }
                        matched = Some(c);
                    }
                    ClassifiedLoad::NotHit | ClassifiedLoad::Unsupported(_) => {}
                }
            }
            matched.unwrap_or(ClassifiedLoad::NotHit)
        }
        _ => ClassifiedLoad::NotHit,
    }
}

fn classify_tri_vertex_loads(
    ir: &SsaProg,
    loads: [Site; 3],
    allowed_blocks: &HashSet<usize>,
) -> [u8; 3] {
    let mut sub_src1_count = [0usize; 3];
    let mut sub_dsts: [Vec<Value>; 3] = [Vec::new(), Vec::new(), Vec::new()];

    for (idx, &site) in loads.iter().enumerate() {
        let Some(w0) = primary_write(ir.inst(site)) else {
            continue;
        };
        let mut seen = HashSet::new();
        let mut work = vec![w0];
        while let Some(v) = work.pop() {
            if !seen.insert(v) || seen.len() > 32 {
                continue;
            }
            if let Some(us) = ir.inst_uses.get(&v) {
                for &u in us {
                    if !allowed_blocks.contains(&u.0) {
                        continue;
                    }
                    let ui = ir.inst(u);
                    match (ui.name(), &ui.fields) {
                        ("v_sub_f32", Fields::Valu(val)) if val.src.len() >= 2 => {
                            if read_op(ui, &val.src[1]) == Some(v) {
                                sub_src1_count[idx] += 1;
                            } else if read_op(ui, &val.src[0]) == Some(v)
                                && let Some(dw) = primary_write(ui)
                            {
                                sub_dsts[idx].push(dw);
                            }
                        }
                        ("v_mul_f32" | "v_mov_b32", _) => {
                            if let Some(dw) = primary_write(ui) {
                                work.push(dw);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(ps) = ir.phi_uses.get(&v) {
                for &(pb, pi) in ps {
                    if allowed_blocks.contains(&pb) {
                        work.push(ir.blocks[pb].phis[pi].value);
                    }
                }
            }
        }
    }

    let Some(v0_idx) = (0..3)
        .max_by_key(|&i| sub_src1_count[i])
        .filter(|&i| sub_src1_count[i] >= 2)
    else {
        return [1, 0, 2];
    };
    let others: Vec<usize> = (0..3).filter(|&i| i != v0_idx).collect();
    let feeds_mad_src0 = |idx: usize| -> bool {
        let mut seen = HashSet::new();
        let mut work = sub_dsts[idx].clone();
        while let Some(v) = work.pop() {
            if !seen.insert(v) || seen.len() > 24 {
                continue;
            }
            if let Some(us) = ir.inst_uses.get(&v) {
                for &u in us {
                    if !allowed_blocks.contains(&u.0) {
                        continue;
                    }
                    let ui = ir.inst(u);
                    match (ui.name(), &ui.fields) {
                        ("v_mad_f32", Fields::Valu(val))
                            if val.neg == 4
                                && val.src.len() >= 2
                                && read_op(ui, &val.src[0]) == Some(v) =>
                        {
                            return true;
                        }
                        ("v_mul_f32" | "v_mov_b32", _) => {
                            if let Some(dw) = primary_write(ui) {
                                work.push(dw);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        false
    };
    let (v1_idx, v2_idx) = if feeds_mad_src0(others[0]) {
        (others[0], others[1])
    } else if feeds_mad_src0(others[1]) {
        (others[1], others[0])
    } else {
        (others[0], others[1])
    };
    let mut roles = [0u8; 3];
    roles[v0_idx] = 0;
    roles[v1_idx] = 1;
    roles[v2_idx] = 2;
    roles
}

fn peel_const_byte_offset_step(inst: &SsaInst) -> Option<(Value, u32)> {
    match (inst.name(), &inst.fields) {
        ("v_or_b32" | "v_add_co_u32" | "v_add_nc_u32", Fields::Valu(val)) if val.src.len() >= 2 => {
            if let Some(k) = const_u32(&val.src[0])
                && k < 256
                && let Some(r) = read_op(inst, &val.src[1])
            {
                return Some((r, k));
            }
            if let Some(k) = const_u32(&val.src[1])
                && k < 256
                && let Some(r) = read_op(inst, &val.src[0])
            {
                return Some((r, k));
            }
        }
        ("s_or_b32" | "s_add_u32", Fields::Sop { src, .. }) if src.len() >= 2 => {
            if let Some(k) = const_u32(&src[0])
                && k < 256
                && let Some(r) = read_op(inst, &src[1])
            {
                return Some((r, k));
            }
            if let Some(k) = const_u32(&src[1])
                && k < 256
                && let Some(r) = read_op(inst, &src[0])
            {
                return Some((r, k));
            }
        }
        _ => {}
    }
    None
}

pub(super) fn strip_const_byte_offset(
    ir: &SsaProg,
    mut v: Value,
    initial_off: i16,
) -> (Value, u32) {
    let mut off = initial_off.max(0) as u32;
    for _ in 0..4 {
        v = ir.strip_mov(v);
        let Some(&site) = ir.def_inst.get(&v) else {
            break;
        };
        if let Some((next, k)) = peel_const_byte_offset_step(ir.inst(site)) {
            off += k;
            v = next;
            continue;
        }
        break;
    }
    (v, off)
}

pub(super) fn collect_dead_preloop_sites(
    ir: &SsaProg,
    tlas: &TlasInfo,
    header: usize,
    loop_blocks: &HashSet<usize>,
    dead_sites: &mut Vec<Site>,
) {
    for &lo_v in &tlas.tlas_lo_vals {
        let Some(uses) = ir.inst_uses.get(&lo_v) else {
            continue;
        };
        for &u in uses {
            if loop_blocks.contains(&u.0) {
                continue;
            }
            let ui = ir.inst(u);
            if ui.name() == "s_or_b32"
                && let Fields::Sop { src, .. } = &ui.fields
                && src.iter().any(|o| const_u32(o) == Some(48))
                && let Some(or_w) = primary_write(ui)
            {
                let mut cand = vec![or_w];
                let mut ci = 0;
                while ci < cand.len() {
                    let cv = cand[ci];
                    ci += 1;
                    if let Some(u2s) = ir.inst_uses.get(&cv) {
                        for &u2 in u2s {
                            if loop_blocks.contains(&u2.0) {
                                continue;
                            }
                            let u2i = ir.inst(u2);
                            if u2i.name() == "v_mov_b32"
                                && let Some(w2) = primary_write(u2i)
                                && !cand.contains(&w2)
                            {
                                cand.push(w2);
                            } else if u2i.name() == "global_load_dword"
                                && let Some(root_val) = primary_write(u2i)
                                && only_feeds_loop(ir, root_val, loop_blocks)
                            {
                                dead_sites.push(u2);
                            }
                        }
                    }
                }
            }
        }
    }

    for phi in &ir.blocks[header].phis {
        let Some(entry_v) = ir.header_phi_entry_val(phi.value, loop_blocks) else {
            continue;
        };
        let sp = ir.strip_mov(entry_v);
        let Some(&shl_site) = ir.def_inst.get(&sp) else {
            continue;
        };
        let shl_inst = ir.inst(shl_site);
        if shl_inst.name() != "v_lshlrev_b32" {
            continue;
        }
        let Fields::Valu(sv) = &shl_inst.fields else {
            continue;
        };
        if sv.src.len() < 2 || const_u32(&sv.src[0]) != Some(2) {
            continue;
        }
        let Some(mb_v) = read_op(shl_inst, &sv.src[1]) else {
            continue;
        };
        let Some(&mb_site) = ir.def_inst.get(&mb_v) else {
            continue;
        };
        let mb_name = ir.inst(mb_site).name();
        let mb_lo_pair = if mb_name == "v_mbcnt_lo_u32_b32" {
            None
        } else if mb_name == "v_mbcnt_hi_u32_b32" {
            if let Fields::Valu(mv) = &ir.inst(mb_site).fields
                && let Some(lo_op) = mv.src.get(1)
                && let Some(lo_v) = read_op(ir.inst(mb_site), lo_op)
                && let Some(&lo_site) = ir.def_inst.get(&lo_v)
                && ir.inst(lo_site).name() == "v_mbcnt_lo_u32_b32"
            {
                Some((lo_v, lo_site))
            } else {
                continue;
            }
        } else {
            continue;
        };
        let only_explicitly_used_by = |v: Value, allowed_site: Site| -> bool {
            let inst_ok = ir.inst_uses.get(&v).is_none_or(|us| {
                us.iter()
                    .all(|&s| s == allowed_site || loop_blocks.contains(&s.0))
            });
            if !inst_ok {
                return false;
            }
            ir.phi_uses
                .get(&v)
                .is_none_or(|ps| ps.iter().all(|&(pb, _)| loop_blocks.contains(&pb)))
        };

        let mut ds_writes = Vec::new();
        let mut all_dead = true;
        if let Some(uses) = ir.inst_uses.get(&sp) {
            for &u in uses {
                if loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if ui.name() == "ds_write_b32"
                    && let Fields::Ds { data, .. } = &ui.fields
                    && data
                        .first()
                        .and_then(|d| read_op(ui, d))
                        .and_then(|dv| ir.const_val(dv))
                        == Some(u32::MAX)
                {
                    ds_writes.push(u);
                } else if ui.name() == "v_mov_b32"
                    && let Some(w) = primary_write(ui)
                    && only_feeds_loop(ir, w, loop_blocks)
                {
                } else {
                    all_dead = false;
                }
            }
        }
        if all_dead && !ds_writes.is_empty() {
            dead_sites.extend(ds_writes);
            if only_explicitly_used_by(mb_v, shl_site) {
                dead_sites.push(mb_site);
                dead_sites.push(shl_site);
                if let Some((lo_v, lo_site)) = mb_lo_pair
                    && only_explicitly_used_by(lo_v, mb_site)
                {
                    dead_sites.push(lo_site);
                }
            }
        }
    }
}

pub(super) fn collect_dead_preloop_bvh32_sites(
    ir: &SsaProg,
    preloop_regs: &[Value],
    all_lifted_blocks: &HashSet<usize>,
    dead_sites: &mut HashMap<Site, u32>,
) {
    let mut visited = HashSet::new();
    let mut work: Vec<Value> = preloop_regs.to_vec();
    while let Some(v) = work.pop() {
        if !visited.insert(v) {
            continue;
        }
        let Some(&site) = ir.def_inst.get(&v) else {
            continue;
        };
        if all_lifted_blocks.contains(&site.0) {
            continue;
        }
        let inst = ir.inst(site);
        let name = inst.name();
        if !matches!(
            name,
            "v_writelane_b32" | "v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32"
        ) {
            continue;
        }
        let only_dead = ir.inst_uses.get(&v).is_none_or(|us| {
            us.iter()
                .all(|&u| all_lifted_blocks.contains(&u.0) || dead_sites.contains_key(&u))
        }) && ir
            .phi_uses
            .get(&v)
            .is_none_or(|ps| ps.iter().all(|&(pb, _)| all_lifted_blocks.contains(&pb)));
        if only_dead {
            dead_sites.insert(site, 0);
            for &(_, rv) in &inst.reads {
                work.push(rv);
            }
        }
    }
}

fn only_feeds_loop(ir: &SsaProg, start: Value, loop_blocks: &HashSet<usize>) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if ui.name() == "v_mov_b32"
                    && let Some(w) = primary_write(ui)
                {
                    work.push(w);
                } else {
                    return false;
                }
            }
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, _) in puses {
                if !loop_blocks.contains(&pb) {
                    return false;
                }
            }
        }
    }
    true
}
