use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};
use pengvin_shader::{
    FourCC, gfx10,
    gfx10::{Fields, Instruction, NULL, Operand},
    native::{lane_mask_width, native_programs},
};

#[allow(dead_code, reason = "the pipeline database reader, which the crate does not export")]
#[path = "../src/d3d12x/shipped.rs"]
mod shipped;

const RESOLVE: &str = "CS_RaytracingResolve";

#[derive(Default)]
struct Program {
    insts: Vec<Instruction>,
    wave64: bool,
    names: BTreeSet<String>,
    containers: usize,
    compute_entries: usize,
    graphics_entries: usize,
}

#[derive(Default)]
struct Corpus {
    programs: HashMap<[u8; 32], Program>,
    failures: BTreeMap<String, usize>,
}

impl Corpus {
    fn add(&mut self, code: &[u8]) -> Option<&mut Program> {
        let insts = match gfx10::decode(code) {
            Ok(insts) => insts,
            Err(why) => {
                *self.failures.entry(format!("decode: {why}")).or_default() += 1;
                return None;
            }
        };
        let mut h = blake3::Hasher::new();
        for i in &insts {
            h.update(&(i.offset as u64).to_le_bytes());
            for w in &i.words {
                h.update(&w.to_le_bytes());
            }
        }
        Some(self.programs.entry(*h.finalize().as_bytes()).or_insert_with(|| {
            let wave64 = insts.iter().filter_map(lane_mask_width).any(|w| w == 64);
            Program { insts, wave64, ..Program::default() }
        }))
    }

    fn fail(&mut self, why: String) {
        *self.failures.entry(why).or_default() += 1;
    }
}

fn load(game: &Path) -> Result<Corpus, String> {
    let mut corpus = Corpus::default();
    let mut by_hash = HashMap::<[u8; 16], String>::new();
    let mut containers = 0;
    shipped::visit_named_containers(game, "", |name, container| {
        containers += 1;
        let container = match container {
            Ok(c) => c,
            Err(why) => return corpus.fail(format!("container: {why}")),
        };
        if let Some(h) = container.part(FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)) {
            by_hash.entry(h.try_into().unwrap()).or_insert_with(|| name.to_owned());
        }
        let Some(part) = pengvin_shader::selected_native_part(&container) else {
            return corpus.fail("container: no DXIL or FSPX part".into());
        };
        match native_programs(part.data) {
            Ok(programs) => {
                if programs.is_empty() {
                    corpus.fail("container: no native program".into());
                }
                for p in programs {
                    if let Some(entry) = corpus.add(&p.code) {
                        entry.containers += 1;
                        entry.names.insert(name.to_owned());
                    }
                }
            }
            Err(why) => corpus.fail(format!("container: {why}")),
        }
    })?;

    let db = shipped::Shipped::open(game)?;
    let named = |meta: &[u8]| shipped::source_hash(meta).and_then(|h| by_hash.get(&h).cloned());
    for k in 0..db.compute_count() {
        let program = db.compute(k).and_then(|c| {
            pengvin_shader::fspx_compute_slices(c.packet, c.hash, c.code, c.meta, None)
                .map(|p| (p, named(c.meta)))
                .map_err(|e| e.to_string())
        });
        match program {
            Ok((p, name)) => {
                if let Some(entry) = corpus.add(&p.code) {
                    entry.compute_entries += 1;
                    entry.names.extend(name);
                }
            }
            Err(why) => corpus.fail(format!("compute entry: {why}")),
        }
    }
    let mut other_stages = 0;
    for k in 0..db.graphics_count() {
        let g = match db.graphics(k) {
            Ok(g) => g,
            Err(why) => {
                corpus.fail(format!("graphics entry: {why}"));
                continue;
            }
        };
        other_stages += usize::from(g.other_stages);
        for (code, meta) in [g.pixel, g.vertex, g.primitive].into_iter().flatten() {
            if let Some(entry) = corpus.add(code) {
                entry.graphics_entries += 1;
                entry.names.extend(named(meta));
            }
        }
    }
    println!(
        "{containers} named containers, {} compute and {} graphics pipeline entries; {other_stages} graphics entries \
         have a stage past pixel/vertex/primitive (not read)",
        db.compute_count(),
        db.graphics_count()
    );
    Ok(corpus)
}

struct Graph {
    blocks: Vec<std::ops::Range<usize>>,
    succ: Vec<Vec<usize>>,
}

fn far_target(insts: &[Instruction], at: usize) -> Option<usize> {
    let n = insts[at].words[0] & 0xFF;
    let mut delta = None;
    for prev in insts[..at].iter().rev().take(4) {
        let w = prev.words[0];
        match prev.name() {
            Some(op @ ("s_add_u32" | "s_sub_u32")) if (w >> 16) & 0x7F == n && prev.words.len() == 2 => {
                let literal = i64::from(prev.words[1] as i32);
                delta = Some(if op == "s_add_u32" { literal } else { -literal });
            }
            Some("s_getpc_b64") if (w >> 16) & 0x7F == n => {
                return usize::try_from(prev.offset as i64 + 4 + delta?).ok();
            }
            _ => {}
        }
    }
    None
}

fn graph(insts: &[Instruction]) -> Graph {
    let index: HashMap<usize, usize> = insts.iter().enumerate().map(|(i, x)| (x.offset, i)).collect();
    let flow: Vec<(bool, bool, Option<usize>)> = insts
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let name = x.name().unwrap_or("");
            let relative = || {
                let next = (x.offset + 4 * x.words.len()) as i64;
                usize::try_from(next + 4 * i64::from(x.words[0] as u16 as i16)).ok().and_then(|t| index.get(&t).copied())
            };
            match name {
                "s_endpgm" | "s_endpgm_saved" | "s_endpgm_ordered_ps_done" | "s_code_end" => (true, false, None),
                "s_branch" => (true, false, relative()),
                "s_call_b64" => (true, true, relative()),
                "s_setpc_b64" => (true, false, far_target(insts, i).and_then(|t| index.get(&t).copied())),
                n if n.starts_with("s_cbranch_") => (true, true, relative()),
                _ => (false, true, None),
            }
        })
        .collect();
    let mut leader = vec![false; insts.len()];
    leader[0] = true;
    for (i, &(ends, _, target)) in flow.iter().enumerate() {
        if let Some(t) = target {
            leader[t] = true;
        }
        if ends && i + 1 < insts.len() {
            leader[i + 1] = true;
        }
    }
    let starts: Vec<usize> = (0..insts.len()).filter(|&i| leader[i]).collect();
    let block_of: HashMap<usize, usize> = starts.iter().enumerate().map(|(b, &i)| (i, b)).collect();
    let blocks: Vec<_> =
        starts.iter().enumerate().map(|(b, &i)| i..starts.get(b + 1).copied().unwrap_or(insts.len())).collect();
    let succ = blocks
        .iter()
        .map(|r| {
            let (_, falls, target) = flow[r.end - 1];
            let next = (falls && r.end < insts.len()).then(|| block_of[&r.end]);
            next.into_iter().chain(target.map(|t| block_of[&t])).collect()
        })
        .collect();
    Graph { blocks, succ }
}

struct Loops {
    outer: Vec<Option<usize>>,
    inner: Vec<Option<usize>>,
    sets: Vec<Vec<usize>>,
}

fn loops(g: &Graph) -> Loops {
    let n = g.blocks.len();
    let mut pred = vec![Vec::new(); n];
    for (b, succ) in g.succ.iter().enumerate() {
        for &s in succ {
            pred[s].push(b);
        }
    }
    let (mut order, mut seen, mut stack) = (Vec::with_capacity(n), vec![false; n], vec![(0usize, 0usize)]);
    seen[0] = true;
    while let Some(&mut (b, ref mut k)) = stack.last_mut() {
        if let Some(&s) = g.succ[b].get(*k) {
            *k += 1;
            if !seen[s] {
                seen[s] = true;
                stack.push((s, 0));
            }
        } else {
            order.push(b);
            stack.pop();
        }
    }
    let mut sets: Vec<Vec<usize>> = Vec::new();
    let mut outer = vec![None; n];
    let mut done = vec![false; n];
    for &root in order.iter().rev() {
        if done[root] {
            continue;
        }
        done[root] = true;
        let (mut component, mut work) = (vec![root], vec![root]);
        while let Some(b) = work.pop() {
            for &p in &pred[b] {
                if seen[p] && !done[p] {
                    done[p] = true;
                    component.push(p);
                    work.push(p);
                }
            }
        }
        if component.len() > 1 || g.succ[root].contains(&root) {
            for &b in &component {
                outer[b] = Some(sets.len());
            }
            sets.push(component);
        }
    }
    let mut number = vec![0; n];
    for (i, &b) in order.iter().enumerate() {
        number[b] = i;
    }
    let mut idom = vec![usize::MAX; n];
    idom[0] = 0;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().rev().filter(|&&b| b != 0) {
            let mut new = usize::MAX;
            for &p in &pred[b] {
                if idom[p] == usize::MAX {
                    continue;
                }
                if new == usize::MAX {
                    new = p;
                    continue;
                }
                let mut other = p;
                while new != other {
                    while number[new] < number[other] {
                        new = idom[new];
                    }
                    while number[other] < number[new] {
                        other = idom[other];
                    }
                }
            }
            if idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    let dominates = |h: usize, mut b: usize| {
        while b != h && b != 0 {
            b = idom[b];
        }
        b == h
    };
    let mut natural = BTreeMap::<usize, BTreeSet<usize>>::new();
    for &latch in &order {
        for &head in &g.succ[latch] {
            if !dominates(head, latch) {
                continue;
            }
            let body = natural.entry(head).or_default();
            body.insert(head);
            let mut work = vec![latch];
            while let Some(b) = work.pop() {
                if body.insert(b) {
                    work.extend(pred[b].iter().copied().filter(|&p| seen[p]));
                }
            }
        }
    }
    let mut inner: Vec<Option<usize>> = outer.clone();
    let mut size = vec![usize::MAX; n];
    for body in natural.into_values() {
        for &b in &body {
            if body.len() < size[b] {
                size[b] = body.len();
                inner[b] = Some(sets.len());
            }
        }
        sets.push(body.into_iter().collect());
    }
    Loops { outer, inner, sets }
}

fn writes_vgpr(inst: &Instruction, fields: &Fields, reg: u8) -> bool {
    let name = inst.name().unwrap_or("");
    let hit = |op: &Operand| match *op {
        Operand::Vector { reg: first, dwords } => {
            (usize::from(first)..usize::from(first) + usize::from(dwords.max(1))).contains(&usize::from(reg))
        }
        _ => false,
    };
    let loads = !name.contains("_store") && (!name.contains("_atomic") || inst.words[0] >> 16 & 1 != 0);
    match fields {
        Fields::Valu(v) => {
            // A relative destination may be any register from its base up.
            if (name.starts_with("v_movreld") || name.starts_with("v_movrelsd") || name.starts_with("v_swaprel"))
                && matches!(v.dst, Some(Operand::Vector { reg: first, .. }) if reg >= first)
            {
                return true;
            }
            v.dst.as_ref().is_some_and(hit) || name.starts_with("v_swap") && v.src.iter().any(hit)
        }
        Fields::Vintrp { dst, .. } => hit(dst),
        Fields::Ds { dst, .. } | Fields::Flat { dst, .. } => dst.as_ref().is_some_and(hit),
        Fields::Buffer { data, .. } => loads && data.as_ref().is_some_and(hit),
        Fields::Image { data, .. } => {
            // The intersect result is four dwords whatever its `dmask` says.
            if name.starts_with("image_bvh") {
                matches!(*data, Operand::Vector { reg: first, .. } if reg >= first && reg - first < 4)
            } else {
                loads && hit(data)
            }
        }
        _ => false,
    }
}

fn scalars(op: &Operand) -> u128 {
    match *op {
        Operand::Scalar { code, dwords } if code != NULL => {
            (0..u32::from(dwords)).fold(0, |m, k| m | 1u128.checked_shl(u32::from(code) + k).unwrap_or(0))
        }
        _ => 0,
    }
}

const BUFFER: u8 = 1;
const IMAGE: u8 = 2;
const SBUFFER: u8 = 4;

fn feeds(g: &Graph, insts: &[Instruction], fields: &[Fields], block: usize, at: usize, sgpr: u128) -> u8 {
    let mut found = 0;
    let mut entry = vec![0u128; g.blocks.len()];
    let mut work = vec![(block, at + 1, sgpr)];
    while let Some((b, from, mut live)) = work.pop() {
        for i in from..g.blocks[b].end {
            if live == 0 {
                break;
            }
            let name = insts[i].name().unwrap_or("");
            let (written, copied) = match &fields[i] {
                Fields::Sop { dst, src, .. } => {
                    let written = dst.as_ref().map_or(0, scalars);
                    let mut copied = 0;
                    if matches!(name, "s_mov_b32" | "s_mov_b64")
                        && let (Some(Operand::Scalar { code: to, .. }), Some(&Operand::Scalar { code, dwords })) =
                            (dst, src.first())
                    {
                        for k in 0..dwords {
                            if live >> (code + k) & 1 != 0 {
                                copied |= 1u128 << (to + k);
                            }
                        }
                    }
                    (written, copied)
                }
                Fields::Smem { data, base, .. } => {
                    if name.starts_with("s_buffer_") && scalars(base) & live != 0 {
                        found |= SBUFFER;
                    }
                    (data.as_ref().filter(|_| !name.contains("_store_")).map_or(0, scalars), 0)
                }
                Fields::Valu(v) => (v.dst.as_ref().map_or(0, scalars) | v.carry.as_ref().map_or(0, scalars), 0),
                Fields::Buffer { rsrc, .. } => {
                    if scalars(rsrc) & live != 0 {
                        found |= BUFFER;
                    }
                    (0, 0)
                }
                Fields::Image { rsrc, sampler, .. } => {
                    if (scalars(rsrc) | sampler.as_ref().map_or(0, scalars)) & live != 0 {
                        found |= IMAGE;
                    }
                    (0, 0)
                }
                _ => (0, 0),
            };
            live = live & !written | copied;
        }
        for &s in &g.succ[b] {
            if live & !entry[s] != 0 {
                entry[s] |= live;
                work.push((s, g.blocks[s].start, entry[s]));
            }
        }
    }
    found
}

const COLUMNS: [&str; 13] = [
    "programs",
    "programs with an invariant read",
    "readlane",
    "const lane",
    "in loop",
    "const in loop",
    "invariant (innermost)",
    "invariant (outermost)",
    "invariant -> buffer/tbuffer V#",
    "invariant -> image T#/S#",
    "invariant -> s_buffer_load V#",
    "s_buffer_load xN reg offset",
    "of those in loop",
];

#[derive(Default, Clone, Copy)]
struct Counts([usize; COLUMNS.len()]);

impl Counts {
    fn add(&mut self, other: &Counts) {
        for (a, b) in self.0.iter_mut().zip(other.0) {
            *a += b;
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Analysis {
    counts: Counts,
    bvh: usize,
    const_feeds: [usize; 3],
    invariant_descriptor: usize,
}

fn analyze(p: &Program) -> Analysis {
    let mut a = Analysis::default();
    a.counts.0[0] = 1;
    if p.insts.is_empty() {
        return a;
    }
    let fields: Vec<Fields> = p.insts.iter().map(|i| i.fields(p.wave64)).collect();
    let g = graph(&p.insts);
    let l = loops(&g);
    let mut written = HashMap::<(usize, u8), bool>::new();
    let mut unwritten = |set: usize, reg: u8| {
        !*written.entry((set, reg)).or_insert_with(|| {
            l.sets[set].iter().any(|&b| g.blocks[b].clone().any(|i| writes_vgpr(&p.insts[i], &fields[i], reg)))
        })
    };
    let c = &mut a.counts.0;
    for (b, range) in g.blocks.iter().enumerate() {
        for i in range.clone() {
            let name = p.insts[i].name().unwrap_or("");
            let looped = l.outer[b].is_some();
            if name.starts_with("image_bvh") {
                a.bvh += 1;
            }
            match &fields[i] {
                Fields::Smem { soffset, .. }
                    if name.starts_with("s_buffer_load_dwordx")
                        && matches!(soffset, Operand::Scalar { code, .. } if *code != NULL) =>
                {
                    c[11] += 1;
                    c[12] += usize::from(looped);
                }
                Fields::Valu(v) if name == "v_readlane_b32" => {
                    let constant = matches!(v.src.get(1), Some(Operand::Const(128..=192) | Operand::Literal(_)));
                    c[2] += 1;
                    c[3] += usize::from(constant);
                    c[4] += usize::from(looped);
                    c[5] += usize::from(looped && constant);
                    if !constant {
                        continue;
                    }
                    let fed = v.dst.as_ref().map_or(0, |d| feeds(&g, &p.insts, &fields, b, i, scalars(d)));
                    for (k, bit) in [BUFFER, IMAGE, SBUFFER].into_iter().enumerate() {
                        a.const_feeds[k] += usize::from(fed & bit != 0);
                    }
                    let Some(&Operand::Vector { reg, .. }) = v.src.first() else { continue };
                    if l.inner[b].is_some_and(|set| unwritten(set, reg)) {
                        c[6] += 1;
                        c[8] += usize::from(fed & BUFFER != 0);
                        c[9] += usize::from(fed & IMAGE != 0);
                        c[10] += usize::from(fed & SBUFFER != 0);
                        a.invariant_descriptor += usize::from(fed != 0);
                    }
                    c[7] += usize::from(l.outer[b].is_some_and(|set| unwritten(set, reg)));
                }
                _ => {}
            }
        }
    }
    c[1] = usize::from(c[6] != 0);
    a
}

fn family(name: &str) -> &str {
    let mut name = name.strip_suffix("_Wrapped").unwrap_or(name);
    while let Some((head, tail)) = name.rsplit_once('_') {
        let number = !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit());
        if !number && !(tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_hexdigit())) {
            break;
        }
        name = head;
    }
    name.trim_end_matches(|c: char| c.is_ascii_digit())
}

fn table(label: &str, rows: &[(String, Counts)]) {
    println!("\n| {label} | {} |", COLUMNS.join(" | "));
    println!("|---{}|", "|--:".repeat(COLUMNS.len()));
    for (name, counts) in rows {
        println!("| {name} | {} |", counts.0.map(|n| n.to_string()).join(" | "));
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let (Some(game), None) = (args.next(), args.next()) else {
        return Err("usage: readlane_census GAME_DIR".into());
    };
    let corpus = load(Path::new(&game))?;
    let programs: Vec<&Program> = corpus.programs.values().collect();
    let threads = std::thread::available_parallelism().map_or(4, usize::from).min(8);
    let analyses: Vec<(&Program, Analysis)> = std::thread::scope(|s| {
        let workers: Vec<_> = programs
            .chunks(programs.len().div_ceil(threads).max(1))
            .map(|chunk| s.spawn(move || chunk.iter().map(|&p| (p, analyze(p))).collect::<Vec<_>>()))
            .collect();
        workers.into_iter().flat_map(|w| w.join().expect("analysis thread")).collect()
    });

    let count = |f: &dyn Fn(&Program) -> bool| programs.iter().filter(|p| f(p)).count();
    println!(
        "{} distinct programs: {} in compute entries, {} in graphics entries, {} only in named containers \
         ({} of the pipeline programs are also a container's); {} unnamed",
        programs.len(),
        count(&|p| p.compute_entries != 0),
        count(&|p| p.graphics_entries != 0),
        count(&|p| !piped(p)),
        count(&|p| piped(p) && p.containers != 0),
        count(&|p| p.names.is_empty()),
    );
    println!(
        "{} programs carry names of more than one family (the first is used)",
        count(&|p| p.names.iter().map(|n| family(n)).collect::<BTreeSet<_>>().len() > 1)
    );
    for (why, n) in &corpus.failures {
        println!("unread: {n} x {why}");
    }
    let (pipeline, containers): (Vec<_>, Vec<_>) = analyses.into_iter().partition(|(p, _)| piped(p));
    report("pipeline database programs", &pipeline);
    report("programs only in named containers", &containers);
    Ok(())
}

fn piped(p: &Program) -> bool {
    p.compute_entries + p.graphics_entries != 0
}

fn report(source: &str, analyses: &[(&Program, Analysis)]) {
    let resolve = |p: &Program| p.names.iter().any(|n| n.starts_with(RESOLVE));
    let mut groups: [(String, Counts); 4] =
        ["all", "CS_RaytracingResolve*", "with image_bvh* (R2 rewrites)", "all others"]
            .map(|n| (n.to_owned(), Counts::default()));
    let mut families = BTreeMap::<String, Counts>::new();
    let mut waves = [0; 2];
    let (mut resolve_bvh, mut feeds_total, mut invariant_descriptor) = (0, [0; 3], 0);
    for (p, a) in analyses {
        groups[0].1.add(&a.counts);
        if resolve(p) {
            resolve_bvh += a.bvh;
            waves[usize::from(p.wave64)] += 1;
        }
        let group = if a.bvh != 0 {
            2
        } else if resolve(p) {
            1
        } else {
            3
        };
        groups[group].1.add(&a.counts);
        if a.bvh == 0 {
            let name = p.names.first().map_or("(unnamed)", |n| family(n));
            families.entry(name.to_owned()).or_default().add(&a.counts);
        }
        for (total, n) in feeds_total.iter_mut().zip(a.const_feeds) {
            *total += n;
        }
        invariant_descriptor += a.invariant_descriptor;
    }
    println!("\n## {source}");
    println!("{RESOLVE}*: {} wave32 and {} wave64 programs, {resolve_bvh} image_bvh* instructions", waves[0], waves[1]);
    println!(
        "const-lane reads feeding (in or out of loops): buffer/tbuffer {}, image {}, s_buffer_load {}; \
         innermost-invariant reads feeding any of them: {invariant_descriptor}",
        feeds_total[0], feeds_total[1], feeds_total[2]
    );
    table("group", &groups);
    let mut ranked: Vec<_> = families.into_iter().collect();
    ranked.sort_by(|a, b| (b.1.0[5], b.1.0[6], &a.0).cmp(&(a.1.0[5], a.1.0[6], &b.0)));
    println!("\n{} families without image_bvh*; top 20 by constant-lane reads in loops", ranked.len());
    ranked.truncate(20);
    table("family", &ranked);
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}
