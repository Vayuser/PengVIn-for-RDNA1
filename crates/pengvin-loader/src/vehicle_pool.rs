//! The fix holds the nodes lock across the per-object update `+0xbc0380` (called at `+0x82cd41`); the lock is the title's recursive one, so the update's four acquires nest.

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// Indices `0..first_free` belong to allocated slots (`slot i` owns `i` and `i + num_slots`).
/// Indices `first_free..head` are free-block descriptors. `head` (`4*N+1`) and `tail` (`4*N+2`)
/// are permanent sentinels.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Node {
    pub next_phys: i16,
    pub prev_phys: i16,
    pub next_free: i16,
    pub prev_free: i16,
    pub offset: u32,
    pub size: u32,
    pub flag10: u8,
    pub flag11: u8,
    pub pad: u16,
}

const _: () = assert!(size_of::<Node>() == 20);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotSummary {
    pub node0: u16,
    pub node1: u16,
    pub off0: u32,
    pub off1: u32,
    pub size0: u16,
    pub size1: u16,
    pub aux_off: u32,
    pub aux_b: u16,
    pub aux_a: u16,
    pub refcount: u8,
    pub ent_cap: u32,
    pub ent_count: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LockSnapshot {
    /// `+0x00`: high 32 bits = owner TID (`0xffffffff` if unlocked), low 32 bits = lock+waiter count.
    pub state: u64,
    /// `+0x08`: high 32 bits = signed semaphore count, bits 0..7 = pool slot (`0x7f` = none).
    pub sem_state: u64,
    /// `+0x10`: recursive lock depth of the current owner.
    pub recursion: u32,
    /// `+0x1c`: configured spin count.
    pub spin_count: u32,
}

impl LockSnapshot {
    pub fn owner_tid(self) -> Option<u32> {
        let tid = (self.state >> 32) as u32;
        (tid != u32::MAX).then_some(tid)
    }

    pub fn waiters_and_holder(self) -> u32 {
        self.state as u32
    }

    pub fn sem_count(self) -> i32 {
        (self.sem_state >> 32) as i32
    }

    pub fn sem_slot(self) -> Option<u8> {
        let slot = (self.sem_state & 0x7f) as u8;
        (slot != 0x7f).then_some(slot)
    }

    pub fn describe(self, label: &str) -> String {
        let owner = match self.owner_tid() {
            Some(tid) => format!("tid {tid} ({tid:#x})"),
            None => "unlocked".to_owned(),
        };
        let sem_slot = match self.sem_slot() {
            Some(slot) => format!("slot {slot}"),
            None => "none".to_owned(),
        };
        format!(
            "{label}: {owner}, count {}, recursion {}, sem(count {}, {sem_slot}), spin {}",
            self.waiters_and_holder(),
            self.recursion,
            self.sem_count(),
            self.spin_count,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DagSnapshot {
    pub ptr: u64,
    /// `[dag+0x48]`: bit 31 = waiter armed (`0x8000_0000`), low 31 bits = pending barriers.
    pub wait_state: u32,
    /// `[dag+0x50]`: Win32 event handle waited on by `DAG::WaitComplete`.
    pub event: u64,
    /// `[dag+0xb0]`: remaining worker nodes before barriers are signaled.
    pub remaining_nodes: u32,
    /// `[dag+0xc1]`: non-zero while the DAG is active.
    pub active: u8,
}

impl DagSnapshot {
    pub fn waiter_armed(self) -> bool {
        self.wait_state & 0x8000_0000 != 0
    }

    pub fn pending_barriers(self) -> u32 {
        self.wait_state & 0x7fff_ffff
    }

    pub fn describe(self, label: &str) -> String {
        format!(
            "{label} @ {:#x}: remaining_nodes {}, wait_state {:#010x} (armed={}, barriers={}), event {:#x}, active {}",
            self.ptr,
            self.remaining_nodes,
            self.wait_state,
            self.waiter_armed(),
            self.pending_barriers(),
            self.event,
            self.active,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolHeader {
    pub nodes_ptr: u64,
    pub nodes_len: u32,
    pub nodes_cap: u32,
    pub slots_ptr: u64,
    pub slots_len: u32,
    pub slots_cap: u32,
    pub total_size: u32,
    pub configured_size: u32,
    pub configured_slots: u32,
    pub num_slots: u16,
    pub first_free: u16,
    pub head: u16,
    pub tail: u16,
    pub initialized: u8,
}

const MAX_IMPLICATED_DUMP: usize = 16;
const MAX_ANOMALY_LINES: usize = 24;
const MAX_SHARED_SAMPLES: usize = 8;

pub fn audit_pool(hdr: &PoolHeader, nodes: &[Node], slots: &[SlotSummary]) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "  vehicle pool (+0x908f020): init {} nodes {:#x} (len {}/{}, read {}), slots {:#x} (len {}/{}, read {}), total_size {:#x} (cfg {:#x}), num_slots {} (cfg {}), first_free {}, head {}, tail {}",
        hdr.initialized,
        hdr.nodes_ptr,
        hdr.nodes_len,
        hdr.nodes_cap,
        nodes.len(),
        hdr.slots_ptr,
        hdr.slots_len,
        hdr.slots_cap,
        slots.len(),
        hdr.total_size,
        hdr.configured_size,
        hdr.num_slots,
        hdr.configured_slots,
        hdr.first_free,
        hdr.head,
        hdr.tail,
    ));

    if nodes.is_empty() {
        lines.push("    pool audit: no nodes read (uninitialized or unreadable)".to_owned());
        return lines;
    }

    let mut anomalies: Vec<String> = Vec::new();
    let mut implicated: BTreeSet<usize> = BTreeSet::new();
    let mut push_anomaly = |msg: String| {
        if anomalies.len() < MAX_ANOMALY_LINES {
            anomalies.push(msg);
        }
    };

    let n = usize::from(hdr.num_slots);
    let first_free = usize::from(hdr.first_free);
    let head = usize::from(hdr.head);
    let tail = usize::from(hdr.tail);
    let expected_first_free = n.saturating_mul(2);
    let expected_head = n.saturating_mul(4).saturating_add(1);
    let expected_tail = n.saturating_mul(4).saturating_add(2);
    let expected_nodes = n.saturating_mul(4).saturating_add(3);

    if first_free != expected_first_free
        || head != expected_head
        || tail != expected_tail
        || hdr.nodes_len as usize != expected_nodes
    {
        push_anomaly(format!(
            "header mismatch: expected first_free={expected_first_free} head={expected_head} tail={expected_tail} nodes_len={expected_nodes}"
        ));
    }
    if head >= nodes.len() || tail >= nodes.len() {
        push_anomaly(format!(
            "sentinel out of range: head={head} tail={tail} nodes.len={}",
            nodes.len()
        ));
        for a in anomalies {
            lines.push(format!("    ANOMALY: {a}"));
        }
        return lines;
    }

    let (free_fwd, free_fwd_ok, free_fwd_sum) = walk_list(
        "next_free",
        head,
        tail,
        nodes,
        |nd| nd.next_free,
        |nd| nd.prev_free,
        true,
        first_free,
        &mut push_anomaly,
        &mut implicated,
    );

    let (free_rev, _, _) = walk_list(
        "prev_free",
        tail,
        head,
        nodes,
        |nd| nd.prev_free,
        |nd| nd.next_free,
        true,
        first_free,
        &mut push_anomaly,
        &mut implicated,
    );
    if free_fwd_ok && free_fwd.len() != free_rev.len() {
        push_anomaly(format!(
            "free list length mismatch: next_free saw {} interior nodes, prev_free saw {}",
            free_fwd.len(),
            free_rev.len()
        ));
    }

    let (phys_fwd, phys_fwd_ok, phys_fwd_sum) = walk_list(
        "next_phys",
        head,
        tail,
        nodes,
        |nd| nd.next_phys,
        |nd| nd.prev_phys,
        false,
        first_free,
        &mut push_anomaly,
        &mut implicated,
    );

    let mut phys_live_count = 0usize;
    let mut phys_free_count = 0usize;
    let mut prev_end: Option<(usize, u32)> = None;
    for &idx in &phys_fwd {
        let nd = nodes[idx];
        if idx < first_free {
            phys_live_count += 1;
        } else {
            phys_free_count += 1;
        }
        if let Some((pidx, expected_off)) = prev_end
            && nd.offset != expected_off
        {
            implicated.insert(pidx);
            implicated.insert(idx);
            push_anomaly(format!(
                "phys discontinuity: node[{pidx}] ends at {expected_off:#x} != node[{idx}].offset {:#x}",
                nd.offset
            ));
        }
        prev_end = Some((idx, nd.offset.wrapping_add(nd.size)));
    }
    if phys_fwd_ok && hdr.total_size != 0 && phys_fwd_sum != u64::from(hdr.total_size) {
        push_anomaly(format!(
            "phys total size mismatch: walked {phys_fwd_sum:#x} != total_size {:#x}",
            hdr.total_size
        ));
    }

    let (phys_rev, _, _) = walk_list(
        "prev_phys",
        tail,
        head,
        nodes,
        |nd| nd.prev_phys,
        |nd| nd.next_phys,
        false,
        first_free,
        &mut push_anomaly,
        &mut implicated,
    );
    if phys_fwd_ok && phys_fwd.len() != phys_rev.len() {
        push_anomaly(format!(
            "phys list length mismatch: next_phys saw {} interior nodes, prev_phys saw {}",
            phys_fwd.len(),
            phys_rev.len()
        ));
    }

    let reachable_free: BTreeSet<usize> = free_fwd.iter().copied().collect();
    let reachable_phys: BTreeSet<usize> = phys_fwd.iter().copied().collect();
    for (idx, nd) in nodes.iter().enumerate().take(head).skip(first_free) {
        let in_free = reachable_free.contains(&idx);
        let in_phys = reachable_phys.contains(&idx);
        if in_phys && !in_free {
            implicated.insert(idx);
            push_anomaly(format!(
                "free node[{idx}] is on phys list (size={:#x}, off={:#x}) but NOT on next_free (prev_free={}, next_free={})",
                nd.size, nd.offset, nd.prev_free, nd.next_free
            ));
        } else if in_free && !in_phys {
            implicated.insert(idx);
            push_anomaly(format!(
                "free node[{idx}] is on next_free (size={:#x}, off={:#x}) but NOT on next_phys (prev_phys={}, next_phys={})",
                nd.size, nd.offset, nd.prev_phys, nd.next_phys
            ));
        } else if nd.size > 0 && !in_free {
            implicated.insert(idx);
            push_anomaly(format!(
                "orphaned free node[{idx}] has size={:#x} off={:#x} with links phys({},{}) free({},{})",
                nd.size, nd.offset, nd.prev_phys, nd.next_phys, nd.prev_free, nd.next_free
            ));
        } else if (nd.prev_free < 0 || nd.next_free < 0)
            && (nd.prev_phys >= 0 || nd.next_phys >= 0)
        {
            implicated.insert(idx);
            push_anomaly(format!(
                "partially unlinked free node[{idx}]: free({},{}) but phys({},{})",
                nd.prev_free, nd.next_free, nd.prev_phys, nd.next_phys
            ));
        }
    }

    let mut active_slots = 0usize;
    let mut shared_slots = 0usize;
    let mut shared_samples = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        if slot.refcount > 0 {
            active_slots += 1;
            if slot.refcount > 1 {
                shared_slots += 1;
                if shared_samples.len() < MAX_SHARED_SAMPLES {
                    shared_samples.push(format!(
                        "slot[{i}](ref={},n0={},n1={},ents={})",
                        slot.refcount, slot.node0, slot.node1, slot.ent_count
                    ));
                }
            }
        }
        let n0 = usize::from(slot.node0);
        let n1 = usize::from(slot.node1);
        if n0 != i || n1 != i + n {
            push_anomaly(format!(
                "slot[{i}] unexpected node ids: node0={n0} (exp {i}), node1={n1} (exp {})",
                i + n
            ));
        }
        for (which, node_idx, slot_size, slot_off) in [
            (0u8, n0, u32::from(slot.size0), slot.off0),
            (1u8, n1, u32::from(slot.size1), slot.off1),
        ] {
            let Some(&nd) = nodes.get(node_idx) else {
                continue;
            };
            let node_live = nd.size > 0 || nd.next_phys >= 0 || nd.prev_phys >= 0;
            if slot.refcount == 0 {
                // `+0xad4fe0` frees both nodes when refcount drops to 0 without zeroing
                // `slot.size0/size1`, so a dead node with stale slot sizes is normal;
                // a LIVE node under `refcount == 0` is a cross-DAG race signature.
                if node_live {
                    implicated.insert(node_idx);
                    push_anomaly(format!(
                        "slot[{i}] refcount=0 but node{which}[{node_idx}] still live (size={:#x}, off={:#x}, phys=({},{}))",
                        nd.size, nd.offset, nd.prev_phys, nd.next_phys
                    ));
                }
            } else {
                // Active slot: `slot.size` and `node.size` (and `offset` when sized) should match
                // outside the brief unlocked window between `+0xbc04d0`/`+0xbc0530` or
                // `+0xbc05b0`/`+0xbc0670`.
                if slot_size != nd.size {
                    implicated.insert(node_idx);
                    push_anomaly(format!(
                        "slot[{i}] (ref={}) node{which}[{node_idx}] size desync: slot={slot_size:#x} vs node={:#x} (off slot={slot_off:#x} node={:#x})",
                        slot.refcount, nd.size, nd.offset
                    ));
                } else if slot_size > 0 && slot_off != nd.offset {
                    implicated.insert(node_idx);
                    push_anomaly(format!(
                        "slot[{i}] (ref={}) node{which}[{node_idx}] offset desync: slot={slot_off:#x} vs node={:#x} (size={slot_size:#x})",
                        slot.refcount, nd.offset
                    ));
                }
            }
            if nd.size > 0 && !reachable_phys.contains(&node_idx) {
                implicated.insert(node_idx);
                push_anomaly(format!(
                    "live alloc node{which}[{node_idx}] (slot[{i}] ref={}) has size={:#x} but is NOT on next_phys",
                    slot.refcount, nd.size
                ));
            }
        }
    }

    if anomalies.is_empty() {
        lines.push(format!(
            "    pool audit: clean (free_blocks {}, live_blocks {}, phys_sum {phys_fwd_sum:#x}, free_sum {free_fwd_sum:#x}, active_slots {active_slots}, shared_slots {shared_slots})",
            phys_free_count, phys_live_count
        ));
    } else {
        lines.push(format!(
            "    pool audit: {} ANOMALIES (free_walk {}, phys_walk {} [live {}, free {}], phys_sum {phys_fwd_sum:#x}, free_sum {free_fwd_sum:#x}, active_slots {active_slots}, shared_slots {shared_slots})",
            anomalies.len(),
            free_fwd.len(),
            phys_fwd.len(),
            phys_live_count,
            phys_free_count,
        ));
        for a in anomalies {
            lines.push(format!("    ANOMALY: {a}"));
        }
    }
    if !shared_samples.is_empty() {
        lines.push(format!(
            "    shared slots (refcount > 1, total {shared_slots}): {}",
            shared_samples.join(", ")
        ));
    }
    if !implicated.is_empty() {
        lines.push(format!(
            "    implicated nodes ({}, showing up to {MAX_IMPLICATED_DUMP}):",
            implicated.len()
        ));
        for idx in implicated.into_iter().take(MAX_IMPLICATED_DUMP) {
            if let Some(nd) = nodes.get(idx) {
                lines.push(format!("      {}", format_node(idx, *nd)));
            }
        }
    }

    lines
}

#[allow(clippy::too_many_arguments)]
fn walk_list(
    name: &str,
    start: usize,
    stop: usize,
    nodes: &[Node],
    step: impl Fn(Node) -> i16,
    back: impl Fn(Node) -> i16,
    is_free_list: bool,
    first_free: usize,
    push_anomaly: &mut impl FnMut(String),
    implicated: &mut BTreeSet<usize>,
) -> (Vec<usize>, bool, u64) {
    let mut visited = vec![false; nodes.len()];
    let mut path = Vec::new();
    let mut interior = Vec::new();
    let mut sum = 0u64;
    let mut cur = start;
    visited[cur] = true;
    path.push(cur);

    for _ in 0..=nodes.len() {
        let next_raw = step(nodes[cur]);
        if next_raw < 0 || next_raw as usize >= nodes.len() {
            implicated.insert(cur);
            push_anomaly(format!(
                "{name} broken link: node[{cur}] -> {next_raw} ({:#06x})",
                next_raw as u16
            ));
            return (interior, false, sum);
        }
        let next = next_raw as usize;
        let back_link = back(nodes[next]);
        if back_link != cur as i16 {
            implicated.insert(cur);
            implicated.insert(next);
            push_anomaly(format!(
                "{name} asymmetric back-link: node[{cur}] -> node[{next}], but node[{next}].back = {back_link} ({:#06x})",
                back_link as u16
            ));
        }
        if next == stop {
            return (interior, true, sum);
        }
        if visited[next] {
            let pos = path.iter().position(|&x| x == next).unwrap_or(0);
            let cycle = &path[pos..];
            for &idx in cycle.iter().take(MAX_IMPLICATED_DUMP) {
                implicated.insert(idx);
            }
            let mut chain = String::new();
            for &idx in cycle.iter().take(12) {
                let _ = write!(chain, "{idx} -> ");
            }
            if cycle.len() > 12 {
                let _ = write!(chain, "... ({} nodes) -> ", cycle.len());
            }
            let _ = write!(chain, "{next}");
            push_anomaly(format!(
                "{name} CYCLE (len {}, after {} steps): {chain}",
                cycle.len(),
                path.len()
            ));
            return (interior, false, sum);
        }
        visited[next] = true;
        path.push(next);
        interior.push(next);
        let nd = nodes[next];
        sum = sum.saturating_add(u64::from(nd.size));
        if is_free_list {
            if next < first_free {
                implicated.insert(next);
                push_anomaly(format!(
                    "{name} contains allocated-range node[{next}] (< first_free {first_free}, size={:#x}, off={:#x})",
                    nd.size, nd.offset
                ));
            }
            if nd.size == 0 {
                implicated.insert(next);
                push_anomaly(format!(
                    "{name} contains zero-sized node[{next}] (off={:#x})",
                    nd.offset
                ));
            }
        }
        cur = next;
    }

    push_anomaly(format!("{name} walk exceeded {} nodes", nodes.len()));
    (interior, false, sum)
}

fn format_node(idx: usize, nd: Node) -> String {
    format!(
        "node[{idx}]: phys(prev={}, next={}) free(prev={}, next={}) off={:#x} size={:#x} flags=({:#04x},{:#04x})",
        nd.prev_phys,
        nd.next_phys,
        nd.prev_free,
        nd.next_free,
        nd.offset,
        nd.size,
        nd.flag10,
        nd.flag11,
    )
}

impl Node {
    /// False only for the state `free_node` (`+0xad5100`) returns early on: size 0 and all
    /// four links -1. An allocated-range node is in that state between a free and its next alloc.
    pub fn live(self) -> bool {
        self.size != 0
            || self.next_phys != -1
            || self.prev_phys != -1
            || self.next_free != -1
            || self.prev_free != -1
    }
}

mod runtime {
    use std::sync::OnceLock;
    use pengvin_probe::Mutex;

    use super::{DagSnapshot, LockSnapshot, Node, PoolHeader, SlotSummary, audit_pool};
    use crate::frame_rate::Patched;
    use crate::resolution::{Site, matches};
    use crate::script_heap::read;
    use crate::seh::{Context, RAX, RCX, RDX, R8};

    /// `movzx eax, word [+0x908f030]; mov r8, [+0x908f020]` at the entry of `+0x2626830` (`alloc_front`).
    const ALLOC_FRONT: Site = Site {
        at: 0x0262_6835,
        what: "vehicle pool alloc_front head/nodes load",
        bytes: &[
            0x0f, 0xb7, 0x05, 0xf4, 0x87, 0xa6, 0x06, 0x4c, 0x8b, 0x05, 0xdd, 0x87, 0xa6, 0x06,
        ],
    };
    /// `mov word [rax+r9*4+4], dx; mov edx, edx; lea rdx, [rdx+rdx*4]` (`+0x2626911`, `unlink_free` / P99b).
    const UNLINK_FREE: Site = Site {
        at: 0x0262_6911,
        what: "vehicle pool unlink_free prev->next store",
        bytes: &[
            0x66, 0x42, 0x89, 0x54, 0x88, 0x04, 0x89, 0xd2, 0x48, 0x8d, 0x14, 0x92,
        ],
    };
    /// `movzx r8d, word [r15+r8*4+2]; jmp +0xad522d` (`+0xad523b`, `free_node` backward `prev_phys` walk).
    const FREE_WALK: Site = Site {
        at: 0x00ad_523b,
        what: "vehicle pool free_node prev_phys walk",
        bytes: &[0x47, 0x0f, 0xb7, 0x44, 0x87, 0x02, 0xeb, 0xea],
    };
    /// `lock xadd [rcx+0x48], eax; test eax, eax; je +0x12; mov rax, [rcx+0x50]; ...; call +0x1784d0` (`DAG::WaitComplete`).
    const DAG_WAIT: Site = Site {
        at: 0x0509_8975,
        what: "DAG::WaitComplete wait arm",
        bytes: &[
            0xf0, 0x0f, 0xc1, 0x41, 0x48, 0x85, 0xc0, 0x74, 0x12, 0x48, 0x8b, 0x41, 0x50, 0x48,
            0x89, 0xce, 0x48, 0x89, 0xc1, 0xe8, 0x43, 0xfb, 0x0d, 0xfb,
        ],
    };
    /// `mov rcx, [+0x93f35d8]; call +0x6c5390` (vehicle compute DAG wait).
    const DAG_VEHICLE: Site = Site {
        at: 0x006c_5354,
        what: "vehicle compute DAG global load",
        bytes: &[
            0x48, 0x8b, 0x0d, 0x7d, 0xe2, 0xd2, 0x08, 0xe8, 0x30, 0x00, 0x00, 0x00,
        ],
    };
    /// `mov rsi, [+0x99aad40]; mov al, [rsi+0x6f8]` (stream/release DAG global load).
    const DAG_STREAM: Site = Site {
        at: 0x0067_b735,
        what: "stream release DAG global load",
        bytes: &[
            0x48, 0x8b, 0x35, 0x04, 0xf6, 0x32, 0x09, 0x8a, 0x86, 0xf8, 0x06, 0x00,
        ],
    };

    const SITES: [&Site; 6] = [
        &ALLOC_FRONT,
        &UNLINK_FREE,
        &FREE_WALK,
        &DAG_WAIT,
        &DAG_VEHICLE,
        &DAG_STREAM,
    ];

    const SLOTS_CAP: usize = 0x0908_efe8;
    const SLOTS_LEN: usize = 0x0908_efec;
    const SLOTS_PTR: usize = 0x0908_eff0;
    const NODES_CAP: usize = 0x0908_f018;
    const NODES_LEN: usize = 0x0908_f01c;
    const NODES_PTR: usize = 0x0908_f020;
    const TOTAL_SIZE: usize = 0x0908_f028;
    const NUM_SLOTS: usize = 0x0908_f02c;
    const FIRST_FREE: usize = 0x0908_f02e;
    const HEAD: usize = 0x0908_f030;
    const TAIL: usize = 0x0908_f032;
    const CFG_SIZE: usize = 0x0908_f038;
    const CFG_SLOTS: usize = 0x0908_f040;
    const INITIALIZED: usize = 0x0908_f046;

    const LOCK_SLOTS: usize = 0x076b_8e50;
    const LOCK_NODES: usize = 0x076b_8e70;

    const DAG_VEHICLE_PTR: usize = 0x093f_35d8;
    const DAG_VEHICLE_CURSOR: usize = 0x093f_3618;
    const DAG_VEHICLE_BUDGET: usize = 0x093f_361c;
    const DAG_STREAM_PTR: usize = 0x099a_ad40;

    const ALLOC_RANGE: std::ops::Range<usize> = 0x0262_6830..0x0262_69e8;
    const FREE_RANGE: std::ops::Range<usize> = 0x00ad_5100..0x00ad_5396;

    const MAX_NODES_READ: usize = 8192;
    const MAX_SLOTS_READ: usize = 2048;
    const SLOT_STRIDE: usize = 0x30;

    struct Title {
        base: usize,
        size: usize,
        off_limits: fn() -> Option<String>,
    }

    static TITLE: OnceLock<Title> = OnceLock::new();

    static LAST: Mutex<Option<(usize, usize, Vec<String>)>> = Mutex::new(None);

    /// # Safety
    /// The image of `size` bytes at `base` stays mapped and none of its code has run yet.
    pub unsafe fn watch(base: usize, size: usize, off_limits: fn() -> Option<String>) {
        let mut matched = 0;
        let mut first_off = None;
        for site in SITES {
            // SAFETY: the caller's promise.
            let found = unsafe { matches(base, size, site) };
            if found == Patched::Done {
                matched += 1;
            } else if first_off.is_none() {
                first_off = Some((site, found));
            }
        }
        if let Some((site, found)) = first_off {
            tracing::warn!(
                site = format_args!("{:#x}", site.at),
                what = site.what,
                ?found,
                "vehicle pool: crash explanation disabled ({matched}/{} sites), the title's bytes are not the ones expected (another build?)",
                SITES.len()
            );
            return;
        }
        let _ = TITLE.set(Title {
            base,
            size,
            off_limits,
        });
        tracing::info!(
            "vehicle pool: crash explanation armed ({matched}/{} sites)",
            SITES.len()
        );
        // SAFETY: the caller's promise; the six sites say this is the build the fix is for.
        match unsafe { hooks::lock_updates(base, size) } {
            Ok(()) => tracing::info!(
                "vehicle pool: the per-object update +0xbc0380 runs under the nodes lock (P79d fix)"
            ),
            Err(e) => tracing::warn!(
                "vehicle pool: the per-object update +0xbc0380 is NOT under the nodes lock (P79d fix off): {e}"
            ),
        }
    }

    /// The nodes lock held across the title's per-object update: the update's own acquires nest
    /// in the title's recursive lock.
    mod hooks {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::LOCK_NODES;
        use crate::detour::{DetourError, call_site};

        /// The title's `sysCriticalSectionToken` acquire.
        const ACQUIRE: usize = 0x0000_4b40;
        /// The per-object update (`(object in rcx, size in edx, object + 0x50 in r8) -> rax`;
        /// its caller passes nothing on the stack and tests `rax`) and its one call.
        const UPDATE: usize = 0x00bc_0380;
        const UPDATE_CALL: usize = 0x0082_cd41;
        /// The title's `sysCriticalSectionToken` release, `(lock in rcx)`: `mov rax, [rcx];
        /// dec dword [rcx+0x10]` (the recursion count) at its start.
        const RELEASE: usize = 0x04d9_dab0;
        const RELEASE_HEAD: [u8; 6] = [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10];

        static ACQUIRE_AT: AtomicUsize = AtomicUsize::new(0);
        static UPDATE_AT: AtomicUsize = AtomicUsize::new(0);
        static RELEASE_AT: AtomicUsize = AtomicUsize::new(0);
        static LOCK_WORD: AtomicUsize = AtomicUsize::new(0);

        fn call_bytes(at: usize, to: usize) -> [u8; 5] {
            let rel = (to as i64 - (at as i64 + 5)) as i32;
            let mut b = [0xE8; 5];
            b[1..].copy_from_slice(&rel.to_le_bytes());
            b
        }

        /// # Safety
        /// As [`super::watch`]: the image of `size` bytes at `base` stays mapped.
        unsafe fn expect(
            base: usize,
            size: usize,
            rva: usize,
            want: &[u8],
        ) -> Result<(), DetourError> {
            if rva + want.len() <= size
                // SAFETY: inside the image (checked against its size), mapped per the caller.
                && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, want.len()) }
                    == want
            {
                Ok(())
            } else {
                Err(DetourError::OtherCode(base + rva))
            }
        }

        /// # Safety
        /// As [`super::watch`]: the image of `size` bytes at `base` stays mapped and none of
        /// its code has run yet.
        pub(super) unsafe fn lock_updates(base: usize, size: usize) -> Result<(), DetourError> {
            // SAFETY: caller's promise on `base..base + size`.
            unsafe {
                expect(
                    base,
                    size,
                    UPDATE_CALL,
                    &call_bytes(base + UPDATE_CALL, base + UPDATE),
                )?;
                expect(base, size, RELEASE, &RELEASE_HEAD)?;
            }
            ACQUIRE_AT.store(base + ACQUIRE, Ordering::Relaxed);
            UPDATE_AT.store(base + UPDATE, Ordering::Relaxed);
            RELEASE_AT.store(base + RELEASE, Ordering::Relaxed);
            LOCK_WORD.store(base + LOCK_NODES, Ordering::Relaxed);
            // SAFETY: the update's one call, checked above; `update_hook` takes its
            // register arguments, passes them on and gives back its `rax`.
            unsafe {
                call_site(
                    base + UPDATE_CALL,
                    &call_bytes(base + UPDATE_CALL, base + UPDATE),
                    (update_hook as extern "win64" fn(usize, usize, usize, usize) -> usize)
                        as usize,
                )
            }
        }

        extern "win64" fn update_hook(object: usize, size: usize, part: usize, r9: usize) -> usize {
            let lock = LOCK_WORD.load(Ordering::Relaxed);
            // SAFETY: the title's acquire and release, `(lock in rcx)`, and the update as
            // [`UPDATE`] says (`r9` passed on as it came).
            let (acquire, release, update) = unsafe {
                (
                    std::mem::transmute::<usize, extern "win64" fn(usize)>(
                        ACQUIRE_AT.load(Ordering::Relaxed),
                    ),
                    std::mem::transmute::<usize, extern "win64" fn(usize)>(
                        RELEASE_AT.load(Ordering::Relaxed),
                    ),
                    std::mem::transmute::<
                        usize,
                        extern "win64" fn(usize, usize, usize, usize) -> usize,
                    >(UPDATE_AT.load(Ordering::Relaxed)),
                )
            };
            acquire(lock);
            let result = update(object, size, part, r9);
            release(lock);
            result
        }

        #[cfg(test)]
        mod tests {
            use super::*;
            use std::sync::atomic::{AtomicU32, AtomicU64};

            #[test]
            fn the_update_runs_under_the_nodes_lock_and_its_result_comes_back() {
                // SAFETY: a fresh read-write-execute page, leaked for the call site's lifetime.
                let page = unsafe {
                    let p = libc::mmap(
                        std::ptr::null_mut(),
                        0x1000,
                        libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                        -1,
                        0,
                    );
                    assert_ne!(p, libc::MAP_FAILED);
                    p as usize
                };
                assert_ne!(page, 0);
                let me = pengvin_linux::thread::tid();
                let (update_caller, update_jump) = (page, page + 0x40);
                let call_at = update_caller + 4;
                let mut caller = vec![0x48, 0x83, 0xec, 0x28];
                caller.extend_from_slice(&call_bytes(call_at, update_jump));
                caller.extend_from_slice(&[0x48, 0x83, 0xc4, 0x28, 0xc3]);
                let mut jump = vec![0x48, 0xb8];
                jump.extend_from_slice(
                    &((test_update as extern "win64" fn(usize, usize, usize, usize) -> usize)
                        as usize as u64)
                        .to_le_bytes(),
                );
                jump.extend_from_slice(&[0xff, 0xe0]);
                // SAFETY: our page.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        caller.as_ptr(),
                        update_caller as *mut u8,
                        caller.len(),
                    );
                    std::ptr::copy_nonoverlapping(
                        jump.as_ptr(),
                        update_jump as *mut u8,
                        jump.len(),
                    );
                }
                let test_lock = Box::leak(Box::new(TestLock {
                    state: AtomicU64::new(u64::from(u32::MAX) << 32),
                    _semaphore: 0,
                    recursion: AtomicU32::new(0),
                }));
                LOCK_WORD.store(test_lock as *const TestLock as usize, Ordering::Relaxed);
                ACQUIRE_AT.store(
                    test_acquire as extern "win64" fn(usize) as usize,
                    Ordering::Relaxed,
                );
                RELEASE_AT.store(
                    test_release as extern "win64" fn(usize) as usize,
                    Ordering::Relaxed,
                );
                UPDATE_AT.store(update_jump, Ordering::Relaxed);
                // SAFETY: the stand-in call, matching; the hook has the update's signature.
                unsafe {
                    call_site(
                        call_at,
                        &call_bytes(call_at, update_jump),
                        (update_hook as extern "win64" fn(usize, usize, usize, usize) -> usize)
                            as usize,
                    )
                    .unwrap();
                }
                // SAFETY: the stand-in caller, `(rcx, rdx, r8) -> rax`.
                let update = unsafe {
                    std::mem::transmute::<usize, extern "win64" fn(usize, usize, usize) -> usize>(
                        update_caller,
                    )
                };
                assert_eq!(
                    update(0x1000, 0x8b, 0x1050),
                    0x1000 ^ 0x55,
                    "the update's rax comes back"
                );
                let seen = *UPDATE_SAW.lock().unwrap();
                assert_eq!(
                    seen,
                    Some((0x1000, 0x8b, 0x1050, me, 1, 2)),
                    "its arguments; the nodes lock held by this thread, once, and its own acquire nested"
                );
                assert_eq!(
                    (
                        test_lock.state.load(Ordering::Relaxed) >> 32,
                        test_lock.recursion.load(Ordering::Relaxed)
                    ),
                    (u64::from(u32::MAX), 0),
                    "released after it"
                );
            }

            #[repr(C)]
            struct TestLock {
                state: AtomicU64,
                _semaphore: u64,
                recursion: AtomicU32,
            }

            static UPDATE_SAW: pengvin_probe::Mutex<Option<(usize, usize, usize, u32, u32, u32)>> =
                pengvin_probe::Mutex::new(None);

            extern "win64" fn test_acquire(lock: usize) {
                // SAFETY: the leaked test lock.
                let lock = unsafe { &*(lock as *const TestLock) };
                let me = pengvin_linux::thread::tid();
                if lock.state.load(Ordering::Relaxed) >> 32 != u64::from(me) {
                    lock.state.store(u64::from(me) << 32, Ordering::Relaxed);
                }
                lock.recursion.fetch_add(1, Ordering::Relaxed);
            }

            extern "win64" fn test_release(lock: usize) {
                // SAFETY: the leaked test lock.
                let lock = unsafe { &*(lock as *const TestLock) };
                if lock.recursion.fetch_sub(1, Ordering::Relaxed) == 1 {
                    lock.state
                        .store(u64::from(u32::MAX) << 32, Ordering::Relaxed);
                }
            }

            extern "win64" fn test_update(
                object: usize,
                size: usize,
                part: usize,
                _r9: usize,
            ) -> usize {
                let at = LOCK_WORD.load(Ordering::Relaxed);
                // SAFETY: the leaked test lock.
                let lock = unsafe { &*(at as *const TestLock) };
                let owner = (lock.state.load(Ordering::Relaxed) >> 32) as u32;
                let began = lock.recursion.load(Ordering::Relaxed);
                test_acquire(at);
                let nested = lock.recursion.load(Ordering::Relaxed);
                test_release(at);
                *UPDATE_SAW.lock().unwrap() =
                    Some((object, size & 0xffff_ffff, part, owner, began, nested));
                object ^ 0x55
            }
        }
    }

    fn read_image<const N: usize>(title: &Title, rva: usize) -> Option<[u8; N]> {
        let end = rva.checked_add(N)?;
        if end > title.size {
            return None;
        }
        // SAFETY: `rva..end` lies inside the mapped title image; any bytes are a `[u8; N]`.
        Some(unsafe { ((title.base + rva) as *const [u8; N]).read_volatile() })
    }

    fn read_lock(title: &Title, rva: usize) -> Option<LockSnapshot> {
        Some(LockSnapshot {
            state: read_image(title, rva).map(u64::from_ne_bytes)?,
            sem_state: read_image(title, rva + 0x08).map(u64::from_ne_bytes)?,
            recursion: read_image(title, rva + 0x10).map(u32::from_ne_bytes)?,
            spin_count: read_image(title, rva + 0x1c).map(u32::from_ne_bytes)?,
        })
    }

    fn read_dag(ptr: u64) -> Option<DagSnapshot> {
        if ptr == 0 {
            return None;
        }
        let base = ptr as usize;
        Some(DagSnapshot {
            ptr,
            wait_state: read::<u32>(base.checked_add(0x48)?)?,
            event: read::<u64>(base.checked_add(0x50)?)?,
            remaining_nodes: read::<u32>(base.checked_add(0xb0)?)?,
            active: read::<u8>(base.checked_add(0xc1)?)?,
        })
    }

    fn read_slot(at: usize) -> Option<SlotSummary> {
        Some(SlotSummary {
            node0: read::<u16>(at)?,
            node1: read::<u16>(at + 0x02)?,
            off0: read::<u32>(at + 0x04)?,
            off1: read::<u32>(at + 0x08)?,
            size0: read::<u16>(at + 0x0c)?,
            size1: read::<u16>(at + 0x0e)?,
            aux_off: read::<u32>(at + 0x10)?,
            aux_b: read::<u16>(at + 0x14)?,
            aux_a: read::<u16>(at + 0x16)?,
            refcount: read::<u8>(at + 0x18)?,
            ent_cap: read::<u32>(at + 0x20)?,
            ent_count: read::<u32>(at + 0x24)?,
        })
    }

    pub fn report() -> Vec<String> {
        let Some(title) = TITLE.get() else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        if let Some(lock) = read_lock(title, LOCK_SLOTS) {
            lines.push(format!("  {}", lock.describe("vehicle lock slots (+0x76b8e50)")));
        }
        if let Some(lock) = read_lock(title, LOCK_NODES) {
            lines.push(format!("  {}", lock.describe("vehicle lock nodes (+0x76b8e70)")));
        }

        let vehicle_dag_ptr =
            read_image(title, DAG_VEHICLE_PTR).map(u64::from_ne_bytes).unwrap_or(0);
        let stream_dag_ptr = read_image(title, DAG_STREAM_PTR).map(u64::from_ne_bytes).unwrap_or(0);
        let cursor = read_image(title, DAG_VEHICLE_CURSOR).map(u32::from_ne_bytes).unwrap_or(0);
        let budget = read_image(title, DAG_VEHICLE_BUDGET).map(u32::from_ne_bytes).unwrap_or(0);

        let hdr = PoolHeader {
            nodes_ptr: read_image(title, NODES_PTR).map(u64::from_ne_bytes).unwrap_or(0),
            nodes_len: read_image(title, NODES_LEN).map(u32::from_ne_bytes).unwrap_or(0),
            nodes_cap: read_image(title, NODES_CAP).map(u32::from_ne_bytes).unwrap_or(0),
            slots_ptr: read_image(title, SLOTS_PTR).map(u64::from_ne_bytes).unwrap_or(0),
            slots_len: read_image(title, SLOTS_LEN).map(u32::from_ne_bytes).unwrap_or(0),
            slots_cap: read_image(title, SLOTS_CAP).map(u32::from_ne_bytes).unwrap_or(0),
            total_size: read_image(title, TOTAL_SIZE).map(u32::from_ne_bytes).unwrap_or(0),
            configured_size: read_image(title, CFG_SIZE).map(u32::from_ne_bytes).unwrap_or(0),
            configured_slots: read_image(title, CFG_SLOTS).map(u32::from_ne_bytes).unwrap_or(0),
            num_slots: read_image(title, NUM_SLOTS).map(u16::from_ne_bytes).unwrap_or(0),
            first_free: read_image(title, FIRST_FREE).map(u16::from_ne_bytes).unwrap_or(0),
            head: read_image(title, HEAD).map(u16::from_ne_bytes).unwrap_or(0),
            tail: read_image(title, TAIL).map(u16::from_ne_bytes).unwrap_or(0),
            initialized: read_image(title, INITIALIZED).map(u8::from_ne_bytes).unwrap_or(0),
        };

        if let Some(why) = (title.off_limits)() {
            lines.push(format!(
                "  vehicle DAGs: vehicle=[+0x93f35d8]={vehicle_dag_ptr:#x} (cursor {cursor}/{budget}), stream=[+0x99aad40]={stream_dag_ptr:#x}; heap not read: {why} (#42)"
            ));
            lines.extend(audit_pool(&hdr, &[], &[]));
            return lines;
        }

        match read_dag(vehicle_dag_ptr) {
            Some(dag) => lines.push(format!(
                "  {}, cursor {cursor}/{budget}",
                dag.describe("vehicle DAG [+0x93f35d8]")
            )),
            None => lines.push(format!(
                "  vehicle DAG [+0x93f35d8] @ {vehicle_dag_ptr:#x}: unreadable or null (cursor {cursor}/{budget})"
            )),
        }
        match read_dag(stream_dag_ptr) {
            Some(dag) => lines.push(format!("  {}", dag.describe("stream DAG [+0x99aad40]"))),
            None => lines.push(format!(
                "  stream DAG [+0x99aad40] @ {stream_dag_ptr:#x}: unreadable or null"
            )),
        }

        let mut nodes = Vec::new();
        if hdr.nodes_ptr != 0 {
            let count = (hdr.nodes_len as usize).min(MAX_NODES_READ);
            nodes.reserve(count);
            for i in 0..count {
                let Some(at) = (hdr.nodes_ptr as usize).checked_add(i * size_of::<Node>()) else {
                    break;
                };
                match read::<Node>(at) {
                    Some(nd) => nodes.push(nd),
                    None => break,
                }
            }
        }

        let mut slots = Vec::new();
        if hdr.slots_ptr != 0 {
            let count = (hdr.slots_len as usize).min(MAX_SLOTS_READ);
            slots.reserve(count);
            for i in 0..count {
                let Some(at) = (hdr.slots_ptr as usize).checked_add(i * SLOT_STRIDE) else {
                    break;
                };
                match read_slot(at) {
                    Some(slot) => slots.push(slot),
                    None => break,
                }
            }
        }

        lines.extend(audit_pool(&hdr, &nodes, &slots));
        lines
    }

    pub(crate) fn explain(at: usize, fault_addr: usize, context: &Context) -> Vec<String> {
        let Some(title) = TITLE.get() else {
            return Vec::new();
        };
        let Some(rva) = at.checked_sub(title.base) else {
            return Vec::new();
        };
        if !ALLOC_RANGE.contains(&rva) && !FREE_RANGE.contains(&rva) {
            return Vec::new();
        }
        if let Ok(last) = LAST.try_lock()
            && let Some((seen_at, seen_addr, lines)) = last.as_ref()
            && *seen_at == at
            && *seen_addr == fault_addr
        {
            return lines.clone();
        }

        let mut lines = Vec::new();
        if rva == UNLINK_FREE.at {
            let prev_free = context.gpr[R8] as i16;
            let next_free = context.gpr[RDX] as i16;
            let nodes_base = context.gpr[RAX];
            let cur_note = if context.gpr[RCX].is_multiple_of(5) {
                format!("node[{}]", context.gpr[RCX] / 5)
            } else {
                format!("rcx={:#x}", context.gpr[RCX])
            };
            let delta = fault_addr.wrapping_sub(nodes_base as usize);
            let why = if prev_free == -1 {
                "prev_free == -1 (0xffff): unlinking an already-unlinked free node (+0x13ffffffec + 4 past nodes base)"
            } else {
                "out-of-range prev_free index in unlink_free"
            };
            lines.push(format!(
                "  vehicle pool fault (#755 P99b) at +{rva:#x} (unlink_free): {why}; cur={cur_note}, prev_free={prev_free} ({:#06x}), next_free={next_free} ({:#06x}), nodes_base={nodes_base:#x}, fault={fault_addr:#x} (base+{delta:#x})",
                prev_free as u16,
                next_free as u16,
            ));
        } else {
            let which = if ALLOC_RANGE.contains(&rva) {
                "alloc/unlink"
            } else {
                "free_node"
            };
            lines.push(format!(
                "  vehicle pool fault (#755) at +{rva:#x} ({which}): fault_addr={fault_addr:#x}"
            ));
        }

        lines.extend(report());
        if let Ok(mut last) = LAST.try_lock() {
            *last = Some((at, fault_addr, lines.clone()));
        }
        lines
    }
}

pub use runtime::{report, watch};

pub(crate) use runtime::explain;
