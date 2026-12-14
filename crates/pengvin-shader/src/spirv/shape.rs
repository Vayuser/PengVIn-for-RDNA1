//! A Phi counts as read when any word of a live instruction equals its id: dead Phis may count as live, never the reverse.

use std::collections::{HashMap, HashSet};

use super::ops::{
    OP_BRANCH, OP_BRANCH_CONDITIONAL, OP_CONSTANT_FALSE, OP_CONSTANT_TRUE, OP_FUNCTION,
    OP_FUNCTION_END, OP_LABEL, OP_LOOP_MERGE, OP_PHI, OP_SELECT, OP_SELECTION_MERGE, OP_SWITCH,
    SPIRV_MAGIC,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpirvShape {
    pub words: usize,
    pub functions: usize,
    pub blocks: usize,
    pub phis: usize,
    pub selects: usize,
    pub redundant_selects: usize,
    pub dead_phis: usize,
    pub unreachable_blocks: usize,
    pub droppable_blocks: usize,
}

impl SpirvShape {
    pub fn add(&mut self, other: &Self) {
        self.words += other.words;
        self.functions += other.functions;
        self.blocks += other.blocks;
        self.phis += other.phis;
        self.selects += other.selects;
        self.redundant_selects += other.redundant_selects;
        self.dead_phis += other.dead_phis;
        self.unreachable_blocks += other.unreachable_blocks;
        self.droppable_blocks += other.droppable_blocks;
    }
}

impl std::fmt::Display for SpirvShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} words, {} blocks, {} phis ({} dead), {} selects ({} redundant), {} unreachable ({} droppable)",
            self.words,
            self.blocks,
            self.phis,
            self.dead_phis,
            self.selects,
            self.redundant_selects,
            self.unreachable_blocks,
            self.droppable_blocks
        )
    }
}

struct Block<'a> {
    label: u32,
    insts: Vec<&'a [u32]>,
}

pub fn spirv_shape(words: &[u32]) -> SpirvShape {
    let mut shape = SpirvShape {
        words: words.len(),
        ..SpirvShape::default()
    };
    if words.len() < 5 || words[0] != SPIRV_MAGIC {
        return shape;
    }
    let mut constant_bools = HashSet::new();
    let mut function: Option<Vec<Block<'_>>> = None;
    let mut at = 5;
    while at < words.len() {
        let count = (words[at] >> 16) as usize;
        let opcode = words[at] & 0xffff;
        if count == 0 || at + count > words.len() {
            break;
        }
        let inst = &words[at..at + count];
        at += count;
        match opcode {
            OP_CONSTANT_TRUE | OP_CONSTANT_FALSE if inst.len() >= 3 => {
                constant_bools.insert(inst[2]);
            }
            OP_FUNCTION => function = Some(Vec::new()),
            OP_FUNCTION_END => {
                if let Some(blocks) = function.take() {
                    shape.functions += 1;
                    count_function(&blocks, &constant_bools, &mut shape);
                }
            }
            OP_LABEL if inst.len() >= 2 => {
                if let Some(blocks) = function.as_mut() {
                    blocks.push(Block {
                        label: inst[1],
                        insts: Vec::new(),
                    });
                }
            }
            _ => {
                if let Some(block) = function.as_mut().and_then(|b| b.last_mut()) {
                    block.insts.push(inst);
                }
            }
        }
    }
    shape
}

fn successors(inst: &[u32]) -> &[u32] {
    match inst[0] & 0xffff {
        OP_BRANCH => inst.get(1..2).unwrap_or(&[]),
        OP_BRANCH_CONDITIONAL => inst.get(2..4).unwrap_or(&[]),
        OP_SWITCH => inst.get(2..).unwrap_or(&[]),
        _ => &[],
    }
}

fn count_function(blocks: &[Block<'_>], constant_bools: &HashSet<u32>, shape: &mut SpirvShape) {
    shape.blocks += blocks.len();
    let Some(first) = blocks.first() else {
        return;
    };
    let by_label: HashMap<u32, usize> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label, i))
        .collect();
    let mut reached = vec![false; blocks.len()];
    reached[0] = true;
    let mut walk = vec![first];
    while let Some(block) = walk.pop() {
        let Some(last) = block.insts.last() else {
            continue;
        };
        let targets = successors(last);
        let targets = if last[0] & 0xffff == OP_SWITCH {
            // Selector, default, then (literal, label) pairs.
            let mut labels = vec![targets.first().copied().unwrap_or(0)];
            labels.extend(targets.iter().skip(2).step_by(2));
            labels
        } else {
            targets.to_vec()
        };
        for t in targets {
            if let Some(&i) = by_label.get(&t)
                && !reached[i]
            {
                reached[i] = true;
                walk.push(&blocks[i]);
            }
        }
    }

    let mut named: HashSet<u32> = HashSet::new();
    for (i, block) in blocks.iter().enumerate() {
        if !reached[i] {
            continue;
        }
        for inst in &block.insts {
            match inst[0] & 0xffff {
                OP_SELECTION_MERGE => named.extend(inst.get(1..2).unwrap_or(&[])),
                OP_LOOP_MERGE => named.extend(inst.get(1..3).unwrap_or(&[])),
                _ => {}
            }
        }
    }
    for (i, block) in blocks.iter().enumerate() {
        if !reached[i] {
            shape.unreachable_blocks += 1;
            if !named.contains(&block.label) {
                shape.droppable_blocks += 1;
            }
        }
    }

    let mut phis: HashMap<u32, &[u32]> = HashMap::new();
    let mut read = HashSet::new();
    for inst in blocks.iter().flat_map(|b| &b.insts) {
        match inst[0] & 0xffff {
            OP_PHI if inst.len() >= 3 => {
                phis.insert(inst[2], inst);
            }
            opcode => {
                if opcode == OP_SELECT && inst.len() >= 6 {
                    shape.selects += 1;
                    if inst[4] == inst[5] || constant_bools.contains(&inst[3]) {
                        shape.redundant_selects += 1;
                    }
                }
                read.extend(inst[1..].iter().copied());
            }
        }
    }
    shape.phis += phis.len();
    let mut live: HashSet<u32> = HashSet::new();
    let mut walk: Vec<u32> = phis
        .keys()
        .copied()
        .filter(|id| read.contains(id))
        .collect();
    while let Some(id) = walk.pop() {
        if !live.insert(id) {
            continue;
        }
        for &w in &phis[&id][3..] {
            if phis.contains_key(&w) && !live.contains(&w) {
                walk.push(w);
            }
        }
    }
    shape.dead_phis += phis.len() - live.len();
}
