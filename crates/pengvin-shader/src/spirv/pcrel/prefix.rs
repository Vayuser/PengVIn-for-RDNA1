use super::{
    Cfg, Fields, Instruction, NULL, Operand, State, Terminator, Val, collect_sgpr_rw, constant,
    scalar,
};

pub(super) struct Prefix {
    pub counter: u8,
    pub last: u32,
    pub sum: u8,
    initial: u32,
    table: u8,
}

impl Prefix {
    pub fn ceiling(&self, st: &State, code: &[u8], pc: u8) -> Option<u32> {
        let Val::Lo(lo, Some(base), _) = st.sgpr(self.table) else {
            return None;
        };
        let Val::Hi(hi, Some(0), _) = st.sgpr(self.table + 1) else {
            return None;
        };
        if lo != pc || hi != pc || base % 4 != 0 {
            return None;
        }
        let words = code
            .get(base as usize..)?
            .get(..4 * (self.last as usize + 1))?;
        words
            .as_chunks::<4>().0.iter()
            .take(self.last as usize)
            .try_fold(self.initial, |sum, word| {
                let next = sum.checked_add(u32::from_le_bytes(*word))?;
                (next <= i32::MAX as u32).then_some(next)
            })
    }
}

fn sop<const N: usize>(i: &Instruction, name: &str) -> Option<(Option<Operand>, [Operand; N])> {
    if i.name()? != name {
        return None;
    }
    let Fields::Sop { dst, src, .. } = i.fields(false) else {
        return None;
    };
    Some((dst, src.try_into().ok()?))
}

fn increment(i: &Instruction, carry: bool) -> Option<(u8, Operand)> {
    let name = i.name()?;
    match (name, carry) {
        ("s_add_u32", false) | ("s_addc_u32", true) | ("s_add_i32", false) => {}
        _ => return None,
    }
    let (dst, [x, y]) = sop(i, name)?;
    let dst = dst?;
    let addend = match (x == dst, y == dst) {
        (true, _) => y,
        (_, true) => x,
        _ => return None,
    };
    Some((scalar(dst)?, addend))
}

fn table_load(insts: &[Instruction], counter: u8) -> Option<(u8, u8, usize)> {
    let [sign, scale, low, high, load, ..] = insts else {
        return None;
    };
    let (dst, [index, bits]) = sop(sign, "s_ashr_i32")?;
    if scalar(dst?)? != counter + 1 || scalar(index)? != counter || constant(bits)? != 31 {
        return None;
    }
    let (addr, [pair, shift]) = sop(scale, "s_lshl_b64")?;
    let Operand::Scalar { code: a, dwords: 2 } = addr? else {
        return None;
    };
    let Operand::Scalar {
        code: source,
        dwords: 2,
    } = pair
    else {
        return None;
    };
    if a >= 105 || source != counter || constant(shift)? != 2 || low.name()? != "s_add_u32" {
        return None;
    }
    let (lo, x) = increment(low, false)?;
    let (hi, y) = increment(high, true)?;
    let table = scalar(x)?;
    if lo != a || hi != a + 1 || scalar(y)? != table + 1 {
        return None;
    }
    let Fields::Smem {
        data: Some(data),
        base,
        offset: 0,
        soffset: Operand::Scalar { code: NULL, .. },
        ..
    } = load.fields(false)
    else {
        return None;
    };
    (load.name()? == "s_load_dword" && Some(base) == addr).then_some((
        table,
        scalar(data)?,
        load.offset,
    ))
}

fn guarded_limit(cfg: &Cfg, guard: usize, init: usize, end: u8) -> Option<u32> {
    let Terminator::Branch {
        cond_op: "s_cbranch_scc1",
        taken,
        not_taken,
    } = cfg.blocks[guard].term
    else {
        return None;
    };
    if init == 0 || taken == init || not_taken != init {
        return None;
    }
    let [.., cap, test] = cfg.blocks[guard].insts.as_slice() else {
        return None;
    };
    let (dst, [x, y]) = sop(cap, "s_min_u32")?;
    let (_, [tested, zero]) = sop(test, "s_cmp_eq_u32")?;
    if scalar(dst?)? != end || scalar(tested)? != end || constant(zero)? != 0 {
        return None;
    }
    constant(x)
        .or_else(|| constant(y))
        .filter(|n| (1..=64).contains(n))
}

fn initial_sum(insts: &[Instruction], counter: u8, sum: u8) -> Option<u32> {
    let [first, second] = insts else { return None };
    let (r, [a]) = sop(first, "s_mov_b32")?;
    let (s, [b]) = sop(second, "s_mov_b32")?;
    let (start, initial) = match (scalar(r?)?, scalar(s?)?) {
        (x, y) if x == counter && y == sum => (a, b),
        (x, y) if x == sum && y == counter => (b, a),
        _ => return None,
    };
    if constant(start)? != 0 {
        return None;
    }
    constant(initial).filter(|&n| n <= i32::MAX as u32)
}

fn every_path_preserves(
    cfg: &Cfg,
    preds: &[Vec<usize>],
    body: usize,
    latch: usize,
    wave64: bool,
    allows: impl Fn(usize, &Instruction, &[bool; 128]) -> bool,
) -> bool {
    let mut pending = vec![latch];
    let mut seen = vec![false; cfg.blocks.len()];
    while let Some(b) = pending.pop() {
        if std::mem::replace(&mut seen[b], true) {
            continue;
        }
        let block = &cfg.blocks[b];
        if b == 0
            || matches!(
                block.term,
                Terminator::Call { .. } | Terminator::IndirectJump { .. }
            )
        {
            return false;
        }
        for i in &block.insts {
            let Some(name) = i.name() else { return false };
            if name.starts_with("s_movrel")
                || name.starts_with("s_set_gpr_idx")
                || name == "s_swappc_b64"
            {
                return false;
            }
            let mut writes = [false; 128];
            collect_sgpr_rw(&i.fields(wave64), name, &mut [false; 128], &mut writes);
            if !allows(b, i, &writes) {
                return false;
            }
        }
        if b != body {
            if preds[b].contains(&latch) {
                return false;
            }
            pending.extend_from_slice(&preds[b]);
        }
    }
    seen[body]
}

pub(super) fn prove(
    cfg: &Cfg,
    preds: &[Vec<usize>],
    step: usize,
    latch: usize,
    wave64: bool,
) -> Option<(usize, Prefix)> {
    let blocks = &cfg.blocks;
    let [.., bump, compare] = blocks[latch].insts.as_slice() else {
        return None;
    };
    let (_, [index, end]) = sop(compare, "s_cmp_eq_u32")?;
    let (counter, one) = increment(bump, false)?;
    let end = scalar(end)?;
    if scalar(index)? != counter || constant(one)? != 1 || preds[step] != [latch] || step == 0 {
        return None;
    }
    let Terminator::Jump(body) = blocks[step].term else {
        return None;
    };
    let mut adds = blocks[step]
        .insts
        .iter()
        .filter(|i| i.name() != Some("s_nop"));
    let (sum, word) = increment(adds.next()?, false)?;
    if adds.next().is_some() || preds[body].len() != 2 {
        return None;
    }
    let init = *preds[body].iter().find(|&&p| p != step)?;
    let [guard] = preds[init][..] else {
        return None;
    };
    if !matches!(blocks[init].term, Terminator::Jump(t) if t == body) {
        return None;
    }
    let limit = guarded_limit(cfg, guard, init, end)?;
    let initial = initial_sum(&blocks[init].insts, counter, sum)?;
    let insts = &blocks[body].insts;
    let (table, loaded, load) = table_load(insts, counter)?;
    let mut protected = [counter, end, sum, table, table + 1, loaded];
    protected.sort_unstable();
    if scalar(word)? != loaded || protected.windows(2).any(|w| w[0] == w[1]) {
        return None;
    }
    let intact = every_path_preserves(cfg, preds, body, latch, wave64, |b, i, writes| {
        protected.iter().all(|&r| {
            !writes[usize::from(r)]
                || r == counter && i.offset == bump.offset
                || r == loaded && b == body && i.offset <= load
        })
    });
    intact.then_some((
        insts[0].offset,
        Prefix {
            counter,
            last: limit - 1,
            sum,
            initial,
            table,
        },
    ))
}
