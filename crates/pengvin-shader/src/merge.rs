//! Near-identical compute programs merged into one: the instructions they share once, each
//! program's own instructions behind a branch on the program running ([`crate::Variants`]).

use std::collections::HashMap;

use crate::Variants;
use crate::gfx10::{self, Instruction};

/// At most this many programs in one merge: one bit each in a [`Variants`] mask.
pub const MAX_PROGRAMS: usize = 32;

/// One merged program.
#[derive(Debug, Clone)]
pub struct Merged {
    pub code: Vec<u8>,
    pub variants: Variants,
}

fn is_branch(inst: &Instruction) -> bool {
    inst.name().is_some_and(|n| n == "s_branch" || n.starts_with("s_cbranch_"))
}

/// Reads or sets the program counter, or holds an offset from it that is not a branch's: the
/// merged layout moves every instruction, so such a program (its constants placed after the code,
/// its calls, its subvector loops) cannot merge.
fn uses_pc(inst: &Instruction) -> bool {
    inst.name().is_some_and(|n| n.contains("pc_b64") || n == "s_call_b64" || n.starts_with("s_subvector_loop_"))
}

/// An instruction's words with a branch's offset cleared.
fn key(inst: &Instruction) -> Vec<u32> {
    let mut w = inst.words.clone();
    if is_branch(inst) {
        w[0] &= 0xFFFF_0000;
    }
    w
}

fn target(inst: &Instruction) -> usize {
    let simm = i64::from(inst.words[0] as u16 as i16);
    (inst.offset as i64 + 4 * inst.words.len() as i64 + 4 * simm) as usize
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Both(usize, usize),
    First(usize),
    Second(usize),
}

/// The shortest edit script between `a` and `b` with at most `limit` edits (Myers), in memory
/// linear in their lengths: split at the middle snake, small pieces aligned by [`align_small`].
fn align<K: PartialEq>(a: &[K], b: &[K], limit: usize) -> Option<Vec<Step>> {
    let (d, _) = middle_snake(a, b, limit)?;
    let mut steps = Vec::with_capacity(a.len().max(b.len()) + d);
    split(a, b, 0, 0, &mut steps);
    Some(steps)
}

/// Below this many edits a piece is aligned keeping every row: at most this squared in memory.
const SMALL: usize = 64;

fn split<K: PartialEq>(a: &[K], b: &[K], a0: usize, b0: usize, out: &mut Vec<Step>) {
    let Some((d, (x, y, u, v))) = middle_snake(a, b, a.len() + b.len()) else { unreachable!("every pair aligns within n + m edits") };
    if d <= SMALL {
        let steps = align_small(a, b, d).unwrap_or_default();
        out.extend(steps.into_iter().map(|s| match s {
            Step::Both(i, j) => Step::Both(a0 + i, b0 + j),
            Step::First(i) => Step::First(a0 + i),
            Step::Second(j) => Step::Second(b0 + j),
        }));
        return;
    }
    split(&a[..x], &b[..y], a0, b0, out);
    out.extend((0..u - x).map(|k| Step::Both(a0 + x + k, b0 + y + k)));
    split(&a[u..], &b[v..], a0 + u, b0 + v, out);
}

/// The edit distance between `a` and `b` when it is at most `limit`, and a snake (x, y) to
/// (u, v) on a shortest path, splitting it into two halves of about half the edits each.
fn middle_snake<K: PartialEq>(a: &[K], b: &[K], limit: usize) -> Option<(usize, (usize, usize, usize, usize))> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let delta = n - m;
    let odd = delta & 1 != 0;
    let half = (limit as isize + 1) / 2 + 1;
    let off = half + 1 + delta.abs();
    let size = (2 * off + 1) as usize;
    let (mut fwd, mut bwd) = (vec![0isize; size], vec![0isize; size]);
    let at = |k: isize| (off + k) as usize;
    for d in 0..=half {
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && fwd[at(k - 1)] < fwd[at(k + 1)]) { fwd[at(k + 1)] } else { fwd[at(k - 1)] + 1 };
            let (x0, y0) = (x, x - k);
            let mut y = y0;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            fwd[at(k)] = x;
            if odd && (delta - (d - 1)..=delta + (d - 1)).contains(&k) && fwd[at(k)] + bwd[at(delta - k)] >= n {
                let edits = (2 * d - 1) as usize;
                return (edits <= limit).then_some((edits, (x0 as usize, y0 as usize, x as usize, y as usize)));
            }
            k += 2;
        }
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && bwd[at(k - 1)] < bwd[at(k + 1)]) { bwd[at(k + 1)] } else { bwd[at(k - 1)] + 1 };
            let (x0, y0) = (x, x - k);
            let mut y = y0;
            while x < n && y < m && a[(n - 1 - x) as usize] == b[(m - 1 - y) as usize] {
                x += 1;
                y += 1;
            }
            bwd[at(k)] = x;
            if !odd && (-d..=d).contains(&(delta - k)) && bwd[at(k)] + fwd[at(delta - k)] >= n {
                let edits = (2 * d) as usize;
                return (edits <= limit).then_some((edits, ((n - x) as usize, (m - y) as usize, (n - x0) as usize, (m - y0) as usize)));
            }
            k += 2;
        }
    }
    None
}

/// The shortest edit script between `a` and `b` with at most `limit` edits (Myers), keeping a
/// row per edit: memory grows with `limit` squared.
fn align_small<K: PartialEq>(a: &[K], b: &[K], limit: usize) -> Option<Vec<Step>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = limit as isize;
    let off = max + 1;
    let mut v = vec![0isize; (2 * max + 3) as usize];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut end = None;
    'search: for d in 0..=max {
        trace.push(v[(off - d - 1) as usize..=(off + d + 1) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]) {
                v[(off + k + 1) as usize]
            } else {
                v[(off + k - 1) as usize] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x;
            if x >= n && y >= m {
                end = Some(d);
                break 'search;
            }
            k += 2;
        }
    }
    let d_end = end?;
    let mut steps = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..=d_end).rev() {
        let t = &trace[d as usize];
        let at = |k: isize| t[(k + d + 1) as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && at(k - 1) < at(k + 1)) { k + 1 } else { k - 1 };
        let prev_x = at(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            steps.push(Step::Both(x as usize, y as usize));
        }
        if x == prev_x {
            y -= 1;
            steps.push(Step::Second(y as usize));
        } else {
            x -= 1;
            steps.push(Step::First(x as usize));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        steps.push(Step::Both(x as usize, y as usize));
    }
    steps.reverse();
    Some(steps)
}

/// The most instructions two programs of `len` instructions may differ in and still merge. Over
/// the title's compute programs (NVIDIA target), 8% groups 395 programs in 166 groups where 2%
/// groups 339 in 146, every 2% group kept, and the merged program is at most 1.29 times the
/// size of an average member.
pub fn edit_limit(len: usize) -> usize {
    len * 2 / 25 + 16
}

/// Patched code and its instruction counts for repeated comparisons with group leaders.
pub struct Candidate {
    code: Vec<u8>,
    len: usize,
    counts: [u32; 256],
}

impl Candidate {
    pub fn new(code: Vec<u8>) -> Option<Self> {
        let insts = gfx10::decode(&code).ok()?;
        let mut counts = [0; 256];
        for inst in &insts {
            let hash = key(inst).into_iter().fold(0u32, |h, w| (h ^ w).wrapping_mul(0x9E37_79B1));
            counts[(hash >> 24) as usize] += 1;
        }
        Some(Self { code, len: insts.len(), counts })
    }

    pub fn near_identical(&self, other: &Self) -> bool {
        let limit = edit_limit(self.len.max(other.len));
        if self.len.abs_diff(other.len) > limit {
            return false;
        }
        // Each insertion or deletion changes one count by one. Collisions can only lower the bound.
        let distance: usize = self.counts.iter().zip(&other.counts).map(|(a, b)| a.abs_diff(*b) as usize).sum();
        distance <= limit && near_identical(&self.code, &other.code)
    }
}

/// Whether `a` and `b` differ in few enough instructions to merge.
pub fn near_identical(a: &[u8], b: &[u8]) -> bool {
    let (Ok(x), Ok(y)) = (gfx10::decode(a), gfx10::decode(b)) else {
        return false;
    };
    let limit = edit_limit(x.len().max(y.len()));
    if x.len().abs_diff(y.len()) > limit {
        return false;
    }
    let (kx, ky): (Vec<_>, Vec<_>) = (x.iter().map(key).collect(), y.iter().map(key).collect());
    let mut count: HashMap<&[u32], isize> = HashMap::new();
    for k in &kx {
        *count.entry(k).or_default() += 1;
    }
    for k in &ky {
        *count.entry(k).or_default() -= 1;
    }
    if count.values().map(|c| c.unsigned_abs()).sum::<usize>() > limit {
        return false;
    }
    middle_snake(&kx, &ky, limit).is_some()
}

struct Slot {
    inst: Instruction,
    mask: u32,
    /// Per program, the index of its instruction this slot is.
    from: Vec<Option<usize>>,
}

/// Merges `programs` (at most [`MAX_PROGRAMS`]): program `n` runs when push-constant word
/// [`crate::spirv::VARIANT`] holds `n`. Refused when they are not near-identical or when the
/// last instruction is some programs' only. A branch or end of some programs only is theirs
/// alone; a shared branch whose programs expect different places is split per place.
pub fn merge(programs: &[&[u8]]) -> Result<Merged, String> {
    if programs.len() < 2 || programs.len() > MAX_PROGRAMS {
        return Err(format!("{} programs: a merge takes 2 to {MAX_PROGRAMS}", programs.len()));
    }
    let lists: Vec<Vec<Instruction>> = programs
        .iter()
        .map(|c| gfx10::decode(c).map_err(|e| format!("{e}")))
        .collect::<Result<_, _>>()?;
    if let Some(inst) = lists.iter().flatten().find(|i| uses_pc(i)) {
        return Err(format!("{} reads or sets the program counter", inst.text(false)));
    }
    let n = lists.len();
    let mut slots: Vec<Slot> = lists[0]
        .iter()
        .enumerate()
        .map(|(i, inst)| {
            let mut from = vec![None; n];
            from[0] = Some(i);
            Slot { inst: inst.clone(), mask: 1, from }
        })
        .collect();
    for (v, list) in lists.iter().enumerate().skip(1) {
        let ks: Vec<Vec<u32>> = slots.iter().map(|s| key(&s.inst)).collect();
        let kp: Vec<Vec<u32>> = list.iter().map(key).collect();
        let limit = edit_limit(ks.len().max(kp.len()));
        let steps = align(&ks, &kp, limit).ok_or_else(|| format!("program {v} differs in more than {limit} instructions"))?;
        let mut old: Vec<Option<Slot>> = slots.into_iter().map(Some).collect();
        let mut next = Vec::with_capacity(old.len() + limit);
        let mut theirs: Vec<Slot> = Vec::new();
        let mut ours: Vec<Slot> = Vec::new();
        let flush = |next: &mut Vec<Slot>, ours: &mut Vec<Slot>, theirs: &mut Vec<Slot>| {
            next.append(ours);
            next.append(theirs);
        };
        for step in steps {
            match step {
                Step::Both(i, j) => {
                    flush(&mut next, &mut ours, &mut theirs);
                    let mut s = old[i].take().ok_or("a slot aligned twice")?;
                    s.mask |= 1 << v;
                    s.from[v] = Some(j);
                    next.push(s);
                }
                Step::First(i) => ours.push(old[i].take().ok_or("a slot aligned twice")?),
                Step::Second(j) => {
                    let mut from = vec![None; n];
                    from[v] = Some(j);
                    theirs.push(Slot { inst: list[j].clone(), mask: 1 << v, from });
                }
            }
        }
        flush(&mut next, &mut ours, &mut theirs);
        slots = next;
    }
    let all = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
    // Other programs go on after a branch or end of some programs only: one must follow it.
    if let Some(s) = slots.last().filter(|s| s.mask != all) {
        return Err(format!("{} ends some programs only and nothing follows it", s.inst.text(false)));
    }
    let slots = anchor_after_ends(split_branches(slots, &lists, n), n, all)?;
    // New offsets, and per program where each of its instructions (and its end) now is.
    let mut offset = Vec::with_capacity(slots.len());
    let mut at = 0usize;
    for s in &slots {
        offset.push(at);
        at += 4 * s.inst.words.len();
    }
    let end = at;
    let mut moved: Vec<HashMap<usize, usize>> = vec![HashMap::new(); n];
    for (k, s) in slots.iter().enumerate() {
        let landing = if k > 0 && slots[k - 1].mask == 0 { k - 1 } else { k };
        for (v, f) in s.from.iter().enumerate() {
            if let Some(i) = f {
                moved[v].insert(lists[v][*i].offset, offset[landing]);
            }
        }
    }
    for (v, code) in programs.iter().enumerate() {
        moved[v].insert(code.len(), end);
    }
    let masks: Vec<u32> = slots.iter().map(|s| s.mask).collect();
    let mut words: Vec<Vec<u32>> = slots.iter().map(|s| s.inst.words.clone()).collect();
    for (k, s) in slots.iter().enumerate() {
        if !is_branch(&s.inst) {
            continue;
        }
        if s.mask == 0 {
            // An anchor ([`anchor_after_ends`]) lands right after the instruction that follows it.
            words[k][0] = (words[k][0] & 0xFFFF_0000) | words[k + 1].len() as u32;
            continue;
        }
        let mut wants = Vec::new();
        for (v, f) in s.from.iter().enumerate() {
            if let Some(i) = f {
                let t = target(&lists[v][*i]);
                wants.push((v, *moved[v].get(&t).ok_or_else(|| format!("program {v} branches to {t:#x}, not an instruction"))?));
            }
        }
        let to = wants.iter().map(|&(_, t)| t).min().ok_or("a branch no program takes")?;
        for &(v, t) in &wants {
            if t == to {
                continue;
            }
            let start = offset.partition_point(|&o| o < to);
            let stop = offset.partition_point(|&o| o < t);
            if masks[start..stop].iter().any(|&m| m & 1 << v != 0) {
                return Err(format!("a shared branch at {:#x} cannot land where program {v} expects", offset[k]));
            }
        }
        let simm = (to as i64 - (offset[k] as i64 + 4 * words[k].len() as i64)) / 4;
        let simm = i16::try_from(simm).ok().ok_or_else(|| "a branch past the 16-bit reach".to_string())?;
        words[k][0] = (words[k][0] & 0xFFFF_0000) | u32::from(simm as u16);
    }
    let code: Vec<u8> = words.iter().flatten().flat_map(|w| w.to_le_bytes()).collect();
    let guards: Vec<(u32, u32)> = offset
        .iter()
        .zip(&masks)
        .filter(|&(_, &m)| m != all)
        .map(|(&o, &m)| (o as u32, m))
        .collect();
    let merged = Merged { code, variants: Variants(guards.into()) };
    check(&merged, &lists, n)?;
    Ok(merged)
}

/// A shared branch lands once for every program that takes it, so each must find none of its
/// own instructions between where the branch lands and where it expects to. Where programs
/// expect places no one landing serves, the branch becomes one copy per set of programs that
/// one landing serves, each copy theirs only: a program takes its copy and skips the others'.
fn split_branches(slots: Vec<Slot>, lists: &[Vec<Instruction>], n: usize) -> Vec<Slot> {
    // Per program, the slot each of its instructions is, and its end after the last slot.
    let mut slot_of: Vec<HashMap<usize, usize>> = vec![HashMap::new(); n];
    for (k, s) in slots.iter().enumerate() {
        for (v, f) in s.from.iter().enumerate() {
            if let Some(i) = f {
                slot_of[v].insert(lists[v][*i].offset, k);
            }
        }
    }
    let ends: Vec<usize> = lists.iter().map(|l| l.last().map_or(0, |i| i.offset + 4 * i.words.len())).collect();
    for (v, &end) in ends.iter().enumerate() {
        slot_of[v].insert(end, slots.len());
    }
    // A landing at slot `to` serves program `v` aiming at slot `t` when none of the slots in between is `v`'s.
    let serves = |to: usize, t: usize, v: usize| t >= to && slots[to..t].iter().all(|s| s.mask & 1 << v == 0);
    let mut out = Vec::with_capacity(slots.len());
    let mut copies: Vec<Vec<usize>> = Vec::new();
    for s in &slots {
        copies.clear();
        if is_branch(&s.inst) {
            let mut wants: Vec<(usize, usize)> = s
                .from
                .iter()
                .enumerate()
                .filter_map(|(v, f)| f.and_then(|i| slot_of[v].get(&target(&lists[v][i])).map(|&t| (t, v))))
                .collect();
            wants.sort_unstable();
            // Nearest target first: a landing serves every later program it skips nothing of.
            let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
            for (t, v) in wants {
                match groups.iter_mut().find(|(to, _)| serves(*to, t, v)) {
                    Some((_, vs)) => vs.push(v),
                    None => groups.push((t, vec![v])),
                }
            }
            if groups.len() > 1 {
                copies = groups.into_iter().map(|(_, vs)| vs).collect();
            }
        }
        if copies.is_empty() {
            out.push(Slot { inst: s.inst.clone(), mask: s.mask, from: s.from.clone() });
            continue;
        }
        for vs in &copies {
            let mut from = vec![None; n];
            for &v in vs {
                from[v] = s.from[v];
            }
            out.push(Slot { inst: s.inst.clone(), mask: vs.iter().fold(0, |m, &v| m | 1 << v), from });
        }
    }
    out
}

/// A jump or end of some programs only: the other programs go on after it.
fn stops(inst: &Instruction) -> bool {
    inst.name().is_some_and(|n| n == "s_branch" || n.starts_with("s_endpgm") || n == "s_code_end")
}

/// The code after a jump or end is read (decoded, and so translated) only where a branch lands
/// on it. After one of some programs only, the other programs go on: an `s_cbranch_scc1` of no
/// program's lands there. No program runs it or reads it back, and the edge it adds is the one
/// the other programs already take past the jump.
fn anchor_after_ends(slots: Vec<Slot>, n: usize, all: u32) -> Result<Vec<Slot>, String> {
    const S_CBRANCH_SCC1: u32 = 0xBF85_0000;
    const S_ENDPGM: u32 = 0xBF81_0000;
    let code: Vec<u8> = [S_CBRANCH_SCC1, S_ENDPGM].iter().flat_map(|w| w.to_le_bytes()).collect();
    let anchor = gfx10::decode(&code).map_err(|e| format!("{e}"))?.swap_remove(0);
    let mut out = Vec::with_capacity(slots.len());
    let last = slots.len().saturating_sub(1);
    for (k, s) in slots.into_iter().enumerate() {
        if k < last && s.mask != all && stops(&s.inst) {
            out.push(Slot { inst: anchor.clone(), mask: 0, from: vec![None; n] });
        }
        out.push(s);
    }
    Ok(out)
}

/// Each program, read out of the merge by skipping the other programs' own instructions, is
/// its own instructions in order, each branch landing on the instruction it did.
fn check(merged: &Merged, lists: &[Vec<Instruction>], n: usize) -> Result<(), String> {
    let insts = gfx10::decode(&merged.code).map_err(|e| format!("{e}"))?;
    for (v, list) in lists.iter().enumerate().take(n) {
        let mine: Vec<&Instruction> = insts
            .iter()
            .filter(|i| merged.variants.mask(i.offset).is_none_or(|m| m & 1 << v != 0))
            .collect();
        if mine.len() != list.len() {
            return Err(format!("program {v} reads back {} instructions of {}", mine.len(), list.len()));
        }
        let index: HashMap<usize, usize> = list.iter().enumerate().map(|(k, i)| (i.offset, k)).collect();
        for (k, (got, want)) in mine.iter().zip(list).enumerate() {
            if key(got) != key(want) {
                return Err(format!("program {v} reads back {} where it has {}", got.text(false), want.text(false)));
            }
            if is_branch(want) {
                let t = target(got);
                let lands = mine.partition_point(|x| x.offset < t);
                let expect = index.get(&target(want)).copied().unwrap_or(list.len());
                if lands != expect {
                    return Err(format!("program {v}'s branch {k} lands on instruction {lands}, not {expect}"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::asm::{Arg, Mods, assemble, program};

    fn valu(name: &str, dst: u8, a: u8, b: u8) -> Vec<u32> {
        assemble(name, Some(Arg::V(dst)), &[Arg::V(a), Arg::V(b)], Mods::default()).expect(name)
    }

    /// `s_cbranch_scc1` over `skip` dwords.
    fn branch_over(skip: u16) -> Vec<u32> {
        vec![0xBF85_0000 | u32::from(skip)]
    }

    fn nop() -> Vec<u32> {
        vec![0xBF80_0000]
    }

    fn names(code: &[u8]) -> Vec<String> {
        gfx10::decode(code).unwrap().iter().map(|i| i.name().unwrap_or("?").to_string()).collect()
    }

    #[test]
    fn grouping_ignores_branch_offsets_at_the_edit_limit() {
        let short = Candidate::new(program(&[branch_over(0)])).unwrap();
        let mut longer = vec![branch_over(17)];
        longer.extend(vec![nop(); 17]);
        let long = Candidate::new(program(&longer)).unwrap();

        assert!(short.near_identical(&long));
        assert!(long.near_identical(&short));
    }

    #[test]
    fn equal_instruction_counts_do_not_guarantee_a_match() {
        let mut a = vec![nop(); 9];
        a.extend(vec![valu("v_add_nc_u32", 1, 1, 2); 9]);
        let first = Candidate::new(program(&a)).unwrap();
        a.reverse();
        let second = Candidate::new(program(&a)).unwrap();

        assert!(!first.near_identical(&second));
    }

    #[test]
    fn a_merge_keeps_shared_instructions_once_and_marks_each_programs_own() {
        let add = || valu("v_add_nc_u32", 1, 1, 2);
        type Case<'a> = (&'a str, Vec<Vec<u32>>, Vec<Vec<u32>>, &'a [&'a str], &'a [(u32, u32)]);
        let cases: [Case<'_>; 4] = [
            (
                "one instruction differs",
                vec![add(), valu("v_xor_b32", 3, 1, 2)],
                vec![add(), valu("v_sub_nc_u32", 3, 1, 2)],
                &["v_add_nc_u32", "v_xor_b32", "v_sub_nc_u32", "s_endpgm"],
                &[(4, 1), (8, 2)],
            ),
            (
                "the second program has one more",
                vec![add(), valu("v_xor_b32", 3, 1, 2)],
                vec![add(), valu("v_or_b32", 4, 1, 2), valu("v_xor_b32", 3, 1, 2)],
                &["v_add_nc_u32", "v_or_b32", "v_xor_b32", "s_endpgm"],
                &[(4, 2)],
            ),
            (
                "a shared branch skips a run that differs",
                vec![branch_over(1), add(), valu("v_xor_b32", 3, 1, 2)],
                vec![branch_over(1), valu("v_sub_nc_u32", 1, 1, 2), valu("v_xor_b32", 3, 1, 2)],
                &["s_cbranch_scc1", "v_add_nc_u32", "v_sub_nc_u32", "v_xor_b32", "s_endpgm"],
                &[(4, 1), (8, 2)],
            ),
            (
                "a shared branch lands on the first program's nop and the second program's end",
                vec![branch_over(0), nop()],
                vec![branch_over(0)],
                &["s_cbranch_scc1", "s_nop", "s_endpgm"],
                &[(4, 1)],
            ),
        ];
        for (name, a, b, want, guards) in cases {
            let merged = merge(&[&program(&a), &program(&b)]).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(names(&merged.code), want, "{name}");
            assert_eq!(&*merged.variants.0, guards, "{name}");
        }
        let merged = merge(&[&program(&[branch_over(1), add(), nop()]), &program(&[branch_over(1), valu("v_sub_nc_u32", 1, 1, 2), nop()])]).unwrap();
        let insts = gfx10::decode(&merged.code).unwrap();
        let after = insts.iter().find(|i| i.name() == Some("s_nop")).unwrap().offset;
        assert_eq!(target(&insts[0]), after, "the shared branch skips both programs' own instructions");
    }

    #[test]
    fn a_merge_is_refused_where_flow_or_too_much_differs() {
        let add = || valu("v_add_nc_u32", 1, 1, 2);
        let many = |name: &str| (0..20).map(|k| valu(name, 1, k, 2)).collect::<Vec<_>>();
        let subvector_loop = vec![0xBD80_0001];
        assert_eq!(gfx10::decode(&program(std::slice::from_ref(&subvector_loop))).unwrap()[0].name(), Some("s_subvector_loop_begin"));
        type Case<'a> = (&'a str, Vec<Vec<u32>>, Vec<Vec<u32>>);
        let cases: [Case<'_>; 3] = [
            ("the program counter read by both", vec![vec![0xBE80_1F00], add()], vec![vec![0xBE80_1F00], add()]),
            ("a subvector loop in both", vec![subvector_loop.clone(), add()], vec![subvector_loop, add(), add()]),
            ("more than the limit differs", many("v_add_nc_u32"), many("v_xor_b32")),
        ];
        for (name, a, b) in cases {
            assert!(merge(&[&program(&a), &program(&b)]).is_err(), "{name}");
        }
        assert!(merge(&[&program(&[add()])]).is_err(), "one program alone");
    }

    /// xorshift64*, seeded per case so a failure names the seed that gives it.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n.max(1)
        }
    }

    #[test]
    fn programs_edited_at_random_merge_and_read_back_as_themselves() {
        const SEEDS: u64 = 100;
        let pool: Vec<Vec<u32>> = ["v_add_nc_u32", "v_xor_b32", "v_or_b32", "v_sub_nc_u32"]
            .iter()
            .flat_map(|op| (0..4u8).map(move |r| valu(op, r, (r + 1) % 4, (r + 2) % 4)))
            .collect();
        for seed in 1..=SEEDS {
            // Arrange: a program, and up to three copies of it with a few instructions inserted, deleted or replaced.
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let inst = |rng: &mut Rng| pool[rng.below(pool.len())].clone();
            let base: Vec<Vec<u32>> = (0..20 + rng.below(100)).map(|_| inst(&mut rng)).collect();
            let mut lists = vec![base.clone()];
            let mut edits = 0;
            for _ in 0..1 + rng.below(3) {
                let mut copy = base.clone();
                for _ in 0..rng.below(6) {
                    let at = rng.below(copy.len());
                    match rng.below(3) {
                        0 => copy.insert(at, inst(&mut rng)),
                        1 if copy.len() > 1 => drop(copy.remove(at)),
                        _ => copy[at] = inst(&mut rng),
                    }
                    edits += 1;
                }
                lists.push(copy);
            }
            let codes: Vec<Vec<u8>> = lists.iter().map(|l| program(l)).collect();

            // Act
            let merged = merge(&codes.iter().map(Vec::as_slice).collect::<Vec<_>>()).unwrap_or_else(|e| panic!("seed {seed}: {e}"));

            // Assert: each program reads back as its own instructions, and the merge adds at most what was edited.
            let insts = gfx10::decode(&merged.code).unwrap();
            for (v, code) in codes.iter().enumerate() {
                let mine: Vec<Vec<u32>> =
                    insts.iter().filter(|i| merged.variants.mask(i.offset).is_none_or(|m| m & 1 << v != 0)).map(|i| i.words.clone()).collect();
                let want: Vec<Vec<u32>> = gfx10::decode(code).unwrap().into_iter().map(|i| i.words).collect();
                assert_eq!(mine, want, "seed {seed}: program {v}");
            }
            assert!(insts.len() <= base.len() + 1 + 2 * edits, "seed {seed}: {} instructions for {edits} edits", insts.len());
        }
    }

    /// Whether `steps` walks all of `a` and `b` in order, pairing only equal elements, and how many edits it makes.
    fn edits_of(steps: &[Step], a: &[u8], b: &[u8]) -> Option<usize> {
        let (mut i, mut j, mut edits) = (0, 0, 0);
        for &step in steps {
            match step {
                Step::Both(x, y) if x == i && y == j && a[x] == b[y] => (i, j) = (i + 1, j + 1),
                Step::First(x) if x == i => (i, edits) = (i + 1, edits + 1),
                Step::Second(y) if y == j => (j, edits) = (j + 1, edits + 1),
                _ => return None,
            }
        }
        (i == a.len() && j == b.len()).then_some(edits)
    }

    #[test]
    fn the_linear_space_alignment_finds_as_few_edits_as_keeping_every_row() {
        for seed in 1..=40u64 {
            // Arrange: two sequences over few symbols, so they differ in tens to hundreds of places.
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let symbols = 2 + rng.below(4);
            let a: Vec<u8> = (0..rng.below(300)).map(|_| rng.below(symbols) as u8).collect();
            let b: Vec<u8> = (0..rng.below(300)).map(|_| rng.below(symbols) as u8).collect();
            let all = a.len() + b.len();

            // Act
            let small = align_small(&a, &b, all).map(|s| edits_of(&s, &a, &b));
            let linear = align(&a, &b, all).map(|s| edits_of(&s, &a, &b));

            // Assert
            let d = small.flatten().unwrap_or_else(|| panic!("seed {seed}: keeping every row gave no script"));
            assert_eq!(linear, Some(Some(d)), "seed {seed}: {} and {} long, {d} edits", a.len(), b.len());
            assert!(align(&a, &b, d.saturating_sub(1)).is_none() || d == 0, "seed {seed}: aligned under its distance");
        }
    }
}
