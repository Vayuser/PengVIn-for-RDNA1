
use super::super::cfg::{Cfg, Terminator};
use crate::gfx10::{Fields, Operand};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RayWalk {
    pub at: usize,
    pub bvh64: bool,
    pub span: Option<(usize, usize)>,
    pub addr: Vec<u8>,
    pub result: u8,
    pub pushes: usize,
    pub pops: usize,
    pub instance_loads: usize,
    pub capped: bool,
    pub exits: Vec<usize>,
    pub results: Vec<u8>,
    pub getters: Vec<Getter>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Getter {
    pub at: usize,
    pub root: u8,
    pub offset: i64,
}

impl RayWalk {
    pub fn ray(&self) -> Option<RayRegs> {
        let n = if self.bvh64 { 2 } else { 1 };
        if self.addr.len() < n + 10 {
            return None;
        }
        let a = &self.addr;
        Some(RayRegs {
            node: a[..n].to_vec(),
            extent: a[n],
            origin: [a[n + 1], a[n + 2], a[n + 3]],
            dir: [a[n + 4], a[n + 5], a[n + 6]],
            inv_dir: [a[n + 7], a[n + 8], a[n + 9]],
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RayRegs {
    pub node: Vec<u8>,
    pub extent: u8,
    pub origin: [u8; 3],
    pub dir: [u8; 3],
    pub inv_dir: [u8; 3],
}

fn block_end(cfg: &Cfg, b: usize) -> usize {
    let block = &cfg.blocks[b];
    let next = cfg.blocks.iter().map(|o| o.offset).filter(|&o| o > block.offset).min();
    next.unwrap_or_else(|| block.insts.last().map_or(block.offset, |i| i.offset + 4 * i.words.len()))
}

fn successors(term: &Terminator) -> Vec<usize> {
    match *term {
        Terminator::Jump(t) => vec![t],
        Terminator::Branch { taken, not_taken, .. } => vec![taken, not_taken],
        Terminator::Call { target, ret_block, .. } => vec![target, ret_block],
        Terminator::IndirectJump { .. } | Terminator::End => vec![],
    }
}

pub fn rayquery_walks(code: &[u8], wave64: bool) -> Result<Vec<RayWalk>, super::super::SpirvError> {
    let cfg = Cfg::build(code, wave64, 0)?;
    let mut ends: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    for (b, block) in cfg.blocks.iter().enumerate() {
        for s in successors(&block.term) {
            if s < cfg.blocks.len() && cfg.blocks[s].offset <= block.offset {
                let end = ends.entry(cfg.blocks[s].offset).or_insert(0);
                *end = (*end).max(block_end(&cfg, b));
            }
        }
    }
    let loops: Vec<(usize, usize)> = ends.into_iter().collect();
    let mut walks = Vec::new();
    for block in &cfg.blocks {
        for inst in &block.insts {
            let Some(name) = inst.name() else { continue };
            if name != "image_bvh64_intersect_ray" && name != "image_bvh_intersect_ray" {
                continue;
            }
            let Fields::Image { data, addr, .. } = inst.fields(wave64) else { continue };
            let mut regs = Vec::new();
            for op in &addr {
                if let Operand::Vector { reg, dwords } = *op {
                    regs.extend((0..dwords).map(|k| reg.saturating_add(k)));
                }
            }
            let result = match data {
                Operand::Vector { reg, .. } => reg,
                _ => 0,
            };
            let span = loops.iter().filter(|&&(head, end)| head <= inst.offset && inst.offset < end).min_by_key(|&&(head, end)| end - head).copied();
            let mut walk = RayWalk {
                at: inst.offset,
                bvh64: name == "image_bvh64_intersect_ray",
                span,
                addr: regs,
                result,
                pushes: 0,
                pops: 0,
                instance_loads: 0,
                capped: false,
                exits: Vec::new(),
                results: Vec::new(),
                getters: Vec::new(),
            };
            if let Some((head, end)) = span {
                let inside = |off: usize| head <= off && off < end;
                for (b, other) in cfg.blocks.iter().enumerate() {
                    if !inside(other.offset) {
                        continue;
                    }
                    for i in &other.insts {
                        let n = i.name().unwrap_or("");
                        if n.starts_with("ds_write") {
                            walk.pushes += 1;
                        } else if n.starts_with("ds_read") || n.starts_with("ds_wrxchg") {
                            walk.pops += 1;
                        } else if n == "global_load_dwordx4" || n == "flat_load_dwordx4" {
                            walk.instance_loads += 1;
                        } else if n == "s_cmpk_gt_u32" && i.words[0] & 0xffff == 0xfffe {
                            walk.capped = true;
                        }
                    }
                    let _ = b;
                    for s in successors(&other.term) {
                        if s < cfg.blocks.len() && !inside(cfg.blocks[s].offset) && !walk.exits.contains(&cfg.blocks[s].offset) {
                            walk.exits.push(cfg.blocks[s].offset);
                        }
                    }
                }
                walk.exits.sort_unstable();
            }
            walks.push(walk);
        }
    }
    walks.sort_by_key(|w| w.at);
    let spans: Vec<(usize, usize)> = walks.iter().filter_map(|w| w.span).collect();
    for walk in &mut walks {
        if let Some(span) = walk.span {
            after_walk(&cfg, wave64, walk, span, &spans);
        }
    }
    Ok(walks)
}

fn vgprs(op: &Operand) -> Vec<u8> {
    match *op {
        Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg.saturating_add(k)).collect(),
        _ => Vec::new(),
    }
}

fn constant(op: &Operand) -> Option<i64> {
    match *op {
        Operand::Const(c @ 128..=192) => Some(i64::from(c) - 128),
        Operand::Const(c @ 193..=208) => Some(192 - i64::from(c)),
        Operand::Literal(v) => Some(i64::from(v)),
        _ => None,
    }
}

fn vgpr_uses(fields: &Fields) -> (Vec<u8>, Vec<u8>) {
    let all = |ops: &[&Option<Operand>]| ops.iter().filter_map(|o| o.as_ref()).flat_map(vgprs).collect::<Vec<u8>>();
    match fields {
        Fields::Valu(v) => (v.src.iter().flat_map(vgprs).collect(), v.dst.as_ref().map(vgprs).unwrap_or_default()),
        Fields::Flat { dst, addr, data, .. } => (all(&[addr, data]), dst.as_ref().map(vgprs).unwrap_or_default()),
        Fields::Buffer { data, addr, .. } => (vgprs(addr), data.as_ref().map(vgprs).unwrap_or_default()),
        Fields::Ds { dst, addr, data, .. } => {
            let mut r = addr.as_ref().map(vgprs).unwrap_or_default();
            r.extend(data.iter().flat_map(vgprs));
            (r, dst.as_ref().map(vgprs).unwrap_or_default())
        }
        Fields::Image { data, addr, .. } => (addr.iter().flat_map(vgprs).collect(), vgprs(data)),
        _ => (Vec::new(), Vec::new()),
    }
}

fn after_walk(cfg: &Cfg, wave64: bool, walk: &mut RayWalk, (head, end): (usize, usize), spans: &[(usize, usize)]) {
    use std::collections::{BTreeSet, HashMap};
    let in_span = |off: usize, (h, e): (usize, usize)| h <= off && off < e;
    let written: BTreeSet<u8> = cfg
        .blocks
        .iter()
        .filter(|b| in_span(b.offset, (head, end)))
        .flat_map(|b| b.insts.iter().flat_map(|i| vgpr_uses(&i.fields(wave64)).1))
        .collect();
    let index: HashMap<usize, usize> = cfg.blocks.iter().enumerate().map(|(k, b)| (b.offset, k)).collect();
    let fenced = |off: usize| spans.iter().any(|&sp| sp != (head, end) && in_span(off, sp) && !(sp.0 <= head && end <= sp.1));
    #[derive(Clone, Default)]
    struct State {
        from: HashMap<u8, (u8, i64)>,
        overwritten: BTreeSet<u8>,
    }
    let mut results = BTreeSet::new();
    let mut getters = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut budget = 600usize;
    let mut stack: Vec<(usize, State)> = walk.exits.iter().filter_map(|e| index.get(e).copied()).map(|b| (b, State::default())).collect();
    while let Some((b, mut st)) = stack.pop() {
        let off = cfg.blocks[b].offset;
        if !seen.insert(b) || in_span(off, (head, end)) || fenced(off) || budget == 0 {
            continue;
        }
        for inst in &cfg.blocks[b].insts {
            budget = budget.saturating_sub(1);
            let fields = inst.fields(wave64);
            let (reads, writes) = vgpr_uses(&fields);
            for r in &reads {
                if written.contains(r) && !st.overwritten.contains(r) {
                    results.insert(*r);
                    st.from.entry(*r).or_insert((*r, 0));
                }
            }
            let name = inst.name().unwrap_or("");
            if name.starts_with("global_load") || name.starts_with("flat_load") || name.starts_with("buffer_load") {
                let (addr, at_offset) = match &fields {
                    Fields::Flat { addr, offset, .. } => (addr.as_ref().map(vgprs).unwrap_or_default(), i64::from(*offset)),
                    Fields::Buffer { addr, offset, .. } => (vgprs(addr), i64::from(*offset)),
                    _ => (Vec::new(), 0),
                };
                if let Some(&(root, off)) = addr.iter().find_map(|r| st.from.get(r)) {
                    getters.insert((inst.offset, root, off + at_offset));
                }
            }
            let derived = reads.iter().find_map(|r| st.from.get(r).copied());
            let added = match &fields {
                Fields::Valu(v) if matches!(name, "v_or_b32" | "v_add_nc_u32" | "v_add_co_u32" | "v_add_u32") => v.src.iter().find_map(constant).unwrap_or(0),
                _ => 0,
            };
            for w in &writes {
                st.overwritten.insert(*w);
                match (derived, &fields) {
                    (Some((root, off)), Fields::Valu(_)) => {
                        st.from.insert(*w, (root, off + added));
                    }
                    _ => {
                        st.from.remove(w);
                    }
                }
            }
        }
        for s in successors(&cfg.blocks[b].term) {
            if s < cfg.blocks.len() {
                stack.push((s, st.clone()));
            }
        }
    }
    walk.getters = getters.into_iter().map(|(at, root, offset)| Getter { at, root, offset }).collect();
    walk.results = results.into_iter().collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn a_walk_loop_is_found_with_its_parts() {
        let bvh = [0xf000_0000 | 0x67 << 18 | 1 | 0xf << 8 | 1 << 15 | 1 << 12, 0x0008_2800];
        let code = bytes(&[
            0x7e28_0280, // 0x00 v_mov_b32 v20, 0
            bvh[0], bvh[1], // 0x04
            0xd834_0000, 0x0000_1817, // 0x0c ds_write_b32 v23, v24
            0xb597_fffe, // 0x14 s_cmpk_gt_u32 s23, 0xfffe
            0xbf84_fffa, // 0x18 s_cbranch_scc0 -> 0x04
            0x3864_50b4, // 0x1c v_or_b32 v50, 52, v40
            0xdc30_8000, 0x337d_0032, // 0x20 global_load_dword v51, v[50:51], off
            0xbf81_0000, // 0x28 s_endpgm
        ]);
        let walks = rayquery_walks(&code, false).unwrap();
        assert_eq!(walks.len(), 1, "{walks:?}");
        let w = &walks[0];
        assert!(w.bvh64);
        assert_eq!(w.at, 4);
        assert_eq!(w.span, Some((4, 0x1c)));
        assert_eq!((w.pushes, w.pops, w.instance_loads, w.capped), (1, 0, 0, true));
        assert_eq!(w.exits, vec![0x1c]);
        assert!(w.results.contains(&40), "{:?}", w.results);
        assert_eq!(w.getters, vec![Getter { at: 0x20, root: 40, offset: 52 }]);
        let ray = w.ray().unwrap();
        assert_eq!((ray.node.clone(), ray.extent, ray.origin, ray.dir, ray.inv_dir), (vec![0, 1], 2, [3, 4, 5], [6, 7, 8], [9, 10, 11]));
        assert_eq!(w.result, 40);
    }
}
