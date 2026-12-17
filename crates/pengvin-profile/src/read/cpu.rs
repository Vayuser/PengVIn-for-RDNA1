use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use serde_json::{Value, json};

use super::text::{grouped, length, ms, percent};
use super::{CUT, NO_PATH, Recording, Sampled, Symbols, WHOLE};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum By {
    Function,
    Module,
    Thread,
}

pub struct Cpu<'a> {
    pub frames: Option<(u64, u64)>,
    pub thread: Option<&'a str>,
    pub under: Option<&'a str>,
    pub limit: usize,
    pub json: bool,
}

pub(crate) struct Row {
    pub stream: u32,
    pub samples: u64,
    pub whole: bool,
    leaf: u32,
    graft: u32,
}

pub(crate) struct Gathered<'a> {
    pub recording: &'a Recording,
    pub symbols: &'a Symbols,
    pub rows: Vec<Row>,
    pub period: u64,
    pub under: Option<Vec<bool>>,
    pub what: String,
}

fn plain(name: &str) -> String {
    name.chars().filter(|c| !matches!(c, '<' | '>' | ' ')).collect::<String>().to_ascii_lowercase()
}

pub(crate) fn matching(symbols: &Symbols, name: &str) -> Result<Vec<bool>, String> {
    let exact: Vec<bool> = symbols.functions.iter().map(|(_, found)| found.eq_ignore_ascii_case(name)).collect();
    if exact.iter().any(|&found| found) {
        return Ok(exact);
    }
    let wanted = plain(name);
    let found: Vec<bool> = (0..symbols.functions.len() as u32).map(|function| plain(symbols.name(function)).contains(&wanted) || plain(&symbols.short(function)).contains(&wanted)).collect();
    if found.iter().any(|&found| found) { Ok(found) } else { Err(format!("no function with {name} in its name was sampled")) }
}

const ESTABLISHED: u64 = 8;

fn stitch(recording: &Recording, symbols: &Symbols, rows: &mut [Row]) {
    let mut by_pool: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (at, row) in rows.iter().enumerate() {
        by_pool.entry(recording.pool(row.stream)).or_default().push(at);
    }
    let mut through: Vec<u64> = vec![0; symbols.path_parent.len()];
    let mut touched: Vec<u32> = Vec::new();
    let mut known: HashMap<u32, (u32, u32)> = HashMap::new();
    for members in by_pool.values() {
        if !members.iter().any(|&at| !rows[at].whole) {
            continue;
        }
        for &at in members.iter().filter(|&&at| rows[at].whole) {
            let mut node = rows[at].leaf;
            while node >= 2 {
                if through[node as usize] == 0 {
                    touched.push(node);
                }
                through[node as usize] += rows[at].samples;
                node = symbols.path_parent[node as usize];
            }
        }
        known.clear();
        for &node in &touched {
            let seen = known.entry(symbols.path_function[node as usize]).or_insert((0, node));
            seen.0 += 1;
        }
        for &at in members {
            if rows[at].whole {
                continue;
            }
            let top = symbols.path_top[rows[at].leaf as usize];
            if top >= 2
                && let Some(&(1, onto)) = known.get(&symbols.path_function[top as usize])
                && through[onto as usize] >= ESTABLISHED
            {
                rows[at].graft = onto;
                rows[at].whole = true;
            }
        }
        for node in touched.drain(..) {
            through[node as usize] = 0;
        }
    }
}

pub(crate) fn gather<'a>(recording: &'a Recording, cpu: &Cpu<'_>) -> Result<Gathered<'a>, String> {
    let symbols = recording.symbols();
    let mask = recording.streams(cpu.thread)?;
    let windowed;
    let sampled: &Sampled = match cpu.frames {
        None => recording.sampled(),
        Some(_) => {
            let (from, to) = recording.window(cpu.frames)?;
            windowed = recording.sampled_in(from, to);
            &windowed
        }
    };
    let wanted = |stream: u32| mask.as_ref().is_none_or(|mask| mask.get(stream as usize).copied().unwrap_or(false));
    let mut rows: Vec<Row> = sampled
        .iter()
        .filter(|((stream, _), _)| wanted(*stream))
        .map(|&((stream, path), samples)| Row { stream, samples, whole: symbols.path_top[path as usize] != CUT && symbols.path_parent[symbols.path_top[path as usize] as usize] == WHOLE, leaf: path, graft: NO_PATH })
        .collect();
    stitch(recording, symbols, &mut rows);
    let under = cpu.under.map(|name| matching(symbols, name)).transpose()?;
    if let Some(wanted) = &under {
        let mut walked = Vec::new();
        let mut known: HashMap<(u32, u32), bool> = HashMap::new();
        rows.retain(|row| {
            *known.entry((row.leaf, row.graft)).or_insert_with(|| {
                walked.clear();
                symbols.walk(row.leaf, row.graft, &mut walked);
                walked.iter().any(|&function| wanted.get(function as usize).copied().unwrap_or(false))
            })
        });
    }
    let mut what = Vec::new();
    match cpu.frames {
        Some((first, last)) if first == last => what.push(format!("frame {first}")),
        Some((first, last)) => what.push(format!("frames {first}..{last}")),
        None => {}
    }
    if let Some(thread) = cpu.thread {
        what.push(format!("thread {thread}"));
    }
    if let Some(under) = cpu.under {
        what.push(format!("under {under}"));
    }
    Ok(Gathered { recording, symbols, rows, period: recording.period(), under, what: what.join(", ") })
}

impl Gathered<'_> {
    pub fn total(&self) -> u64 {
        self.rows.iter().map(|row| row.samples).sum()
    }

    pub fn leaf(&self, row: &Row) -> u32 {
        self.symbols.path_function[row.leaf as usize]
    }

    pub fn path(&self, row: &Row, out: &mut Vec<u32>) {
        out.clear();
        self.symbols.walk(row.leaf, row.graft, out);
    }

    fn paths(&self) -> Vec<((u32, u32), u64, bool)> {
        let mut by: HashMap<(u32, u32), (u64, bool)> = HashMap::new();
        for row in &self.rows {
            let entry = by.entry((row.leaf, row.graft)).or_insert((0, row.whole));
            entry.0 += row.samples;
        }
        let mut all: Vec<((u32, u32), u64, bool)> = by.into_iter().map(|(path, (samples, whole))| (path, samples, whole)).collect();
        all.sort_unstable();
        all
    }

    fn below<'p>(&self, path: &'p [u32]) -> &'p [u32] {
        match &self.under {
            Some(wanted) => match path.iter().rposition(|&function| wanted.get(function as usize).copied().unwrap_or(false)) {
                Some(outermost) => &path[..=outermost],
                None => path,
            },
            None => path,
        }
    }

    pub fn functions(&self) -> HashMap<u32, (u64, u64)> {
        let mut out: HashMap<u32, (u64, u64)> = HashMap::new();
        let mut walked: Vec<u32> = Vec::new();
        for ((leaf, graft), samples, _) in self.paths() {
            walked.clear();
            self.symbols.walk(leaf, graft, &mut walked);
            let below = self.below(&walked).len();
            walked.truncate(below);
            if let Some(&leaf) = walked.first() {
                out.entry(leaf).or_default().0 += samples;
            }
            walked.sort_unstable();
            walked.dedup();
            for &function in &walked {
                out.entry(function).or_default().1 += samples;
            }
        }
        out
    }

    fn header(&self, out: &mut String) {
        let total = self.total();
        let of = if self.what.is_empty() { String::new() } else { format!(" · {}", self.what) };
        let _ = writeln!(out, "{} samples = {} of cpu{}{of}", grouped(total), length(total * self.period), self.recording.space());
        self.warn(out);
    }

    pub fn warn(&self, out: &mut String) {
        if let Some(lost) = self.recording.sample_loss_ceiling() {
            let _ = writeln!(out, "! up to {:.1}% of cpu samples lost across the run; the same ring also carries faults and tagged ops", lost * 100.0);
        }
    }

    fn none(&self) -> String {
        let why = self.recording.summary.get("sampler").filter(|sampler| sampler.starts_with("off")).cloned();
        let of = if self.what.is_empty() { String::new() } else { format!(" for {}", self.what) };
        format!("no samples{of}{}\n", why.map(|why| format!(": the sampler was {why}")).unwrap_or_default())
    }
}

fn modules(gathered: &Gathered<'_>, functions: &HashMap<u32, (u64, u64)>) -> Vec<(String, u64, Vec<(u32, u64)>)> {
    let mut by: BTreeMap<&str, (u64, Vec<(u32, u64)>)> = BTreeMap::new();
    for (&function, &(own, _)) in functions.iter().filter(|(_, time)| time.0 > 0) {
        let entry = by.entry(gathered.symbols.module(function)).or_default();
        entry.0 += own;
        entry.1.push((function, own));
    }
    let mut all: Vec<(String, u64, Vec<(u32, u64)>)> = by
        .into_iter()
        .map(|(module, (own, mut inside))| {
            inside.sort_by_key(|&(function, own)| (std::cmp::Reverse(own), function));
            (module.to_owned(), own, inside)
        })
        .collect();
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    all
}

pub(crate) fn module_line(modules: &[(String, u64, Vec<(u32, u64)>)], total: u64) -> String {
    let shown = modules.iter().take(6).filter(|(_, own, _)| own * 100 >= total).count();
    let mut parts: Vec<String> = modules.iter().take(shown).map(|(module, own, _)| format!("{module} {}", percent(*own, total))).collect();
    if modules.len() > shown {
        let rest: u64 = modules.iter().skip(shown).map(|(_, own, _)| own).sum();
        parts.push(format!("{} more {}", modules.len() - shown, percent(rest, total)));
    }
    parts.join(" · ")
}

pub(crate) fn counters(recording: &Recording, cpu: &Cpu<'_>) -> Result<HashMap<String, [u64; 4]>, String> {
    let (from, to) = recording.window(cpu.frames)?;
    let mask = recording.streams(cpu.thread)?;
    let mut out: HashMap<String, [u64; 4]> = HashMap::new();
    let Some(rows) = recording.table("cpu counters", from, to) else {
        return Ok(out);
    };
    let def = recording.facts.get("cpu counters");
    let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
    let columns = [get("instructions"), get("cycles"), get("misses"), get("ran")];
    for (i, &stream) in rows.stream.iter().enumerate() {
        if !mask.as_ref().is_none_or(|mask| mask.get(stream as usize).copied().unwrap_or(false)) {
            continue;
        }
        let into = out.entry(recording.pool(stream).to_owned()).or_default();
        for (at, column) in columns.iter().enumerate() {
            into[at] += column.get(i).copied().unwrap_or(0);
        }
    }
    Ok(out)
}

pub fn top(recording: &Recording, cpu: &Cpu<'_>, by: By, inclusive: bool) -> Result<String, String> {
    let gathered = gather(recording, cpu)?;
    let (symbols, period, total) = (gathered.symbols, gathered.period, gathered.total());
    if total == 0 && !cpu.json {
        return Ok(gathered.none());
    }
    let functions = gathered.functions();
    let modules = modules(&gathered, &functions);
    let inside = |inside: &[(u32, u64)]| -> Vec<(String, u64)> { inside.iter().take(3).map(|&(function, own)| (symbols.short(function), own)).collect() };
    let mut threads: Vec<(String, u64, usize, HashMap<u32, u64>)> = Vec::new();
    if by == By::Thread {
        let mut pools: BTreeMap<&str, (u64, std::collections::BTreeSet<u32>, HashMap<u32, u64>)> = BTreeMap::new();
        for row in &gathered.rows {
            let entry = pools.entry(recording.pool(row.stream)).or_default();
            entry.0 += row.samples;
            entry.1.insert(row.stream);
            *entry.2.entry(gathered.leaf(row)).or_default() += row.samples;
        }
        threads = pools.into_iter().map(|(pool, (samples, streams, leaves))| (pool.to_owned(), samples, streams.len(), leaves)).collect();
        threads.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }
    let leaves = |leaves: &HashMap<u32, u64>| -> Vec<(String, u64)> {
        let mut all: Vec<(u32, u64)> = leaves.iter().map(|(&function, &samples)| (function, samples)).collect();
        all.sort_by_key(|&(function, samples)| (std::cmp::Reverse(samples), function));
        all.iter().take(3).map(|&(function, samples)| (symbols.short(function), samples)).collect()
    };
    let mut all: Vec<(u32, u64, u64)> = functions.iter().map(|(&function, &(own, whole))| (function, own, whole)).collect();
    all.sort_by_key(|&(function, own, whole)| (std::cmp::Reverse(if inclusive { whole } else { own }), std::cmp::Reverse(own), function));
    let to_ms = |samples: u64| (samples * period) as f64 / 1e6;
    if cpu.json {
        let rows: Vec<Value> = match by {
            By::Function => all
                .iter()
                .take(cpu.limit)
                .map(|&(function, own, whole)| {
                    json!({"function": symbols.short(function), "module": symbols.module(function), "self_ms": to_ms(own), "total_ms": to_ms(whole)})
                })
                .collect(),
            By::Module => modules
                .iter()
                .take(cpu.limit)
                .map(|(module, own, functions)| {
                    json!({"module": module, "self_ms": to_ms(*own), "top": inside(functions).iter().map(|(name, own)| json!({"function": name, "self_ms": to_ms(*own)})).collect::<Vec<_>>()})
                })
                .collect(),
            By::Thread => {
                let counted = counters(recording, cpu)?;
                threads
                    .iter()
                    .take(cpu.limit)
                    .map(|(pool, samples, count, inside)| {
                        let counters = counted.get(pool.as_str()).map(|&[instructions, cycles, misses, ran]| json!({"instructions": instructions, "cycles": cycles, "cache_misses": misses, "counted_ms": ran as f64 / 1e6}));
                        json!({"thread": pool, "threads": count, "cpu_ms": to_ms(*samples), "counters": counters, "top": leaves(inside).iter().map(|(name, own)| json!({"function": name, "self_ms": to_ms(*own)})).collect::<Vec<_>>()})
                    })
                    .collect()
            }
        };
        let value = json!({
            "samples": total,
            "cpu_ms": to_ms(total),
            "sample_loss_ceiling": recording.sample_loss_ceiling(),
            "of": gathered.what,
            "modules": modules.iter().map(|(module, own, _)| json!({"module": module, "self_ms": to_ms(*own)})).collect::<Vec<_>>(),
            "rows": rows,
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    gathered.header(&mut out);
    let share = |samples: u64| format!("{:.1}", samples as f64 * 100.0 / total as f64);
    let tops = |tops: Vec<(String, u64)>| tops.iter().map(|(name, own)| format!("{name} {}", percent(*own, total))).collect::<Vec<_>>().join(" · ");
    match by {
        By::Function => {
            let _ = writeln!(out, "modules  {}", module_line(&modules, total));
            let shown = &all[..all.len().min(cpu.limit)];
            let wide = shown.iter().map(|row| symbols.module(row.0).chars().count()).max().unwrap_or(0).min(24);
            let _ = writeln!(out, "{:>9} {:>5} {:>9}  {:<wide$}  function", "self ms", "%", "total ms", "module");
            for &(function, own, whole) in shown {
                let _ = writeln!(out, "{:>9} {:>5} {:>9}  {:<wide$}  {}", ms(own * period), share(own), ms(whole * period), symbols.module(function), symbols.short(function));
            }
            if all.len() > shown.len() {
                let rest: u64 = all[shown.len()..].iter().map(|row| row.1).sum();
                let _ = writeln!(out, "{:>9} {:>5} {:>9}  {} more functions", ms(rest * period), share(rest), "", all.len() - shown.len());
            }
        }
        By::Module => {
            let _ = writeln!(out, "{:>9} {:>5}  module: its functions with the most time of their own", "self ms", "%");
            for (module, own, functions) in modules.iter().take(cpu.limit) {
                let _ = writeln!(out, "{:>9} {:>5}  {module}: {}", ms(own * period), share(*own), tops(inside(functions)));
            }
        }
        By::Thread => {
            let counted = counters(recording, cpu)?;
            let frames = recording.frames_in(recording.window(cpu.frames)?.0, recording.window(cpu.frames)?.1).len().max(1) as f64;
            let columns = |pool: &str| -> String {
                match counted.get(pool) {
                    Some(&[instructions, cycles, misses, _]) if cycles > 0 => format!(
                        "{:>9.1} {:>5.2} {:>8.2}  ",
                        instructions as f64 / frames / 1e6,
                        instructions as f64 / cycles as f64,
                        misses as f64 * 1000.0 / instructions.max(1) as f64
                    ),
                    _ if counted.is_empty() => String::new(),
                    _ => format!("{:>9} {:>5} {:>8}  ", "", "", ""),
                }
            };
            let header = if counted.is_empty() { String::new() } else { format!("{:>9} {:>5} {:>8}  ", "Minstr/fr", "ipc", "miss/ki") };
            let _ = writeln!(out, "{:>9} {:>5}  {header}thread: the functions it was sampled in most", "cpu ms", "%");
            for (pool, samples, count, inside) in threads.iter().take(cpu.limit) {
                let times = if *count > 1 { format!(" ×{count}") } else { String::new() };
                let _ = writeln!(out, "{:>9} {:>5}  {}{pool}{times}: {}", ms(samples * period), share(*samples), columns(pool), tops(leaves(inside)));
            }
            if !counted.is_empty() {
                let _ = writeln!(out, "counters: instructions a frame, instructions a cycle, cache misses a thousand instructions");
            }
        }
    }
    Ok(out)
}

#[derive(Default)]
struct Branch {
    samples: u64,
    own: u64,
    children: HashMap<u32, Branch>,
}

impl Branch {
    fn add(&mut self, path: &[u32], samples: u64) {
        self.samples += samples;
        match path.split_first() {
            Some((first, rest)) => self.children.entry(*first).or_default().add(rest, samples),
            None => self.own += samples,
        }
    }

    fn sorted(&self) -> Vec<(u32, &Branch)> {
        let mut all: Vec<(u32, &Branch)> = self.children.iter().map(|(&function, branch)| (function, branch)).collect();
        all.sort_by_key(|&(function, branch)| (std::cmp::Reverse(branch.samples), function));
        all
    }
}

struct Printed<'a> {
    nearest: bool,
    period: u64,
    whole: u64,
    floor: u64,
    depth: usize,
    arrow: &'a str,
    names: &'a dyn Fn(u32) -> String,
}

impl Printed<'_> {
    fn lines(&self, branch: &Branch, depth: usize, out: &mut String, tree: &mut Vec<Value>) {
        let mut hidden = (0usize, 0u64);
        for (function, mut child) in branch.sorted() {
            if child.samples < self.floor || depth >= self.depth {
                hidden = (hidden.0 + 1, hidden.1 + child.samples);
                continue;
            }
            let mut names = vec![(self.names)(function)];
            let top = child;
            loop {
                let next = child.sorted();
                match next.first() {
                    Some(&(function, only)) if only.samples * 10 >= child.samples * 9 && child.own * 20 <= child.samples => {
                        names.push((self.names)(function));
                        child = only;
                    }
                    _ => break,
                }
            }
            let full = names.clone();
            if names.len() > 5 {
                let more = format!("… {} more", names.len() - 4);
                if self.nearest {
                    names.truncate(4);
                    names.push(more);
                } else {
                    names.splice(1..names.len() - 3, [more]);
                }
            }
            let own = if child.own > 0 && !child.children.is_empty() { format!("  (self {})", ms(child.own * self.period)) } else { String::new() };
            let _ = writeln!(
                out,
                "{:>9} {:>5}  {}{}{own}",
                ms(top.samples * self.period),
                percent(top.samples, self.whole),
                "  ".repeat(depth),
                names.join(self.arrow)
            );
            let names = full;
            let mut inner = Vec::new();
            self.lines(child, depth + 1, out, &mut inner);
            tree.push(json!({
                "path": names,
                "ms": (top.samples * self.period) as f64 / 1e6,
                "self_ms": (child.own * self.period) as f64 / 1e6,
                "under": inner,
            }));
        }
        if hidden.0 > 0 && hidden.0 < branch.children.len() {
            let _ = writeln!(out, "{:>9} {:>5}  {}{} more", ms(hidden.1 * self.period), percent(hidden.1, self.whole), "  ".repeat(depth), hidden.0);
        }
    }
}

fn matched(symbols: &Symbols, wanted: &[bool]) -> String {
    let mut names: Vec<String> = wanted.iter().enumerate().filter(|(_, found)| **found).map(|(function, _)| symbols.short(function as u32)).collect();
    names.sort();
    names.dedup();
    match names.len() {
        1 => names.remove(0),
        count => format!("{count} functions ({})", super::text::joined(&names, 4)),
    }
}

pub fn callers(recording: &Recording, name: &str, cpu: &Cpu<'_>, depth: usize, least: f64) -> Result<String, String> {
    let gathered = gather(recording, cpu)?;
    let symbols = gathered.symbols;
    let wanted = matching(symbols, name)?;
    let is = |function: u32| wanted.get(function as usize).copied().unwrap_or(false);
    let mut root = Branch::default();
    let mut own = 0;
    let mut walked = Vec::new();
    for ((leaf, graft), samples, whole) in gathered.paths() {
        walked.clear();
        symbols.walk(leaf, graft, &mut walked);
        let Some(innermost) = walked.iter().position(|&function| is(function)) else {
            continue;
        };
        if innermost == 0 {
            own += samples;
        }
        let mut path: Vec<u32> = walked[innermost + 1..].to_vec();
        if !whole {
            path.push(u32::MAX);
        }
        root.add(&path, samples);
    }
    let total = gathered.total();
    if root.samples == 0 {
        return Err(format!("no sample has {name} on its stack{}", if gathered.what.is_empty() { String::new() } else { format!(" for {}", gathered.what) }));
    }
    let names = |function: u32| if function == u32::MAX { "[the stack was cut here]".to_owned() } else { symbols.short(function) };
    let printed = Printed {
        nearest: true,
        period: gathered.period,
        whole: root.samples,
        floor: ((root.samples as f64 * least / 100.0).ceil() as u64).max(1),
        depth,
        arrow: " ← ",
        names: &names,
    };
    let mut out = String::new();
    let of = if gathered.what.is_empty() { String::new() } else { format!(" · {}", gathered.what) };
    let _ = writeln!(
        out,
        "{}: {} ms with it on the stack ({} of the cpu sampled), {} ms in its own code{of}",
        matched(symbols, &wanted),
        ms(root.samples * gathered.period),
        percent(root.samples, total),
        ms(own * gathered.period),
    );
    gathered.warn(&mut out);
    let _ = writeln!(out, "{:>9} {:>5}  who called it, each line the callers of the line above", "ms", "%");
    let mut tree = Vec::new();
    printed.lines(&root, 0, &mut out, &mut tree);
    if cpu.json {
        let value = json!({
            "function": matched(symbols, &wanted),
            "ms": (root.samples * gathered.period) as f64 / 1e6,
            "self_ms": (own * gathered.period) as f64 / 1e6,
            "of": gathered.what,
            "sample_loss_ceiling": recording.sample_loss_ceiling(),
            "callers": tree,
        });
        return Ok(format!("{value}\n"));
    }
    Ok(out)
}

pub fn tree(recording: &Recording, name: Option<&str>, cpu: &Cpu<'_>, depth: usize, least: f64) -> Result<String, String> {
    let gathered = gather(recording, cpu)?;
    let symbols = gathered.symbols;
    let wanted = name.map(|name| matching(symbols, name)).transpose()?;
    let pools: Vec<&str> = (0..recording.threads.len() as u32).map(|stream| recording.pool(stream)).collect();
    let mut pool_ids: Vec<&str> = pools.clone();
    pool_ids.sort_unstable();
    pool_ids.dedup();
    const POOL: u32 = 1 << 31;
    let mut root = Branch::default();
    let mut walked = Vec::new();
    let mut path: Vec<u32> = Vec::new();
    for row in &gathered.rows {
        gathered.path(row, &mut walked);
        path.clear();
        match &wanted {
            Some(wanted) => {
                let Some(outermost) = walked.iter().rposition(|&function| wanted.get(function as usize).copied().unwrap_or(false)) else {
                    continue;
                };
                path.extend(walked[..outermost].iter().rev());
            }
            None => {
                let pool = pool_ids.binary_search(&pools[row.stream as usize]).unwrap_or(0) as u32;
                path.push(POOL | pool);
                if !row.whole {
                    path.push(u32::MAX);
                }
                path.extend(walked.iter().rev());
            }
        }
        root.add(&path, row.samples);
    }
    if root.samples == 0 {
        return match name {
            Some(name) => Err(format!("no sample has {name} on its stack")),
            None => Ok(gathered.none()),
        };
    }
    let names = |function: u32| match function {
        u32::MAX => "[stacks cut above here]".to_owned(),
        pool if pool & POOL != 0 => format!("thread {}", pool_ids[(pool & !POOL) as usize]),
        function => symbols.short(function),
    };
    let printed = Printed {
        nearest: false,
        period: gathered.period,
        whole: root.samples,
        floor: ((root.samples as f64 * least / 100.0).ceil() as u64).max(1),
        depth,
        arrow: " → ",
        names: &names,
    };
    let mut out = String::new();
    let of = if gathered.what.is_empty() { String::new() } else { format!(" · {}", gathered.what) };
    match &wanted {
        Some(wanted) => {
            let _ = writeln!(
                out,
                "{}: {} ms with it on the stack ({} of the cpu sampled), {} ms in its own code{of}",
                matched(symbols, wanted),
                ms(root.samples * gathered.period),
                percent(root.samples, gathered.total()),
                ms(root.own * gathered.period),
            );
        }
        None => {
            let _ = writeln!(out, "{} samples = {} of cpu{}{of}", grouped(root.samples), length(root.samples * gathered.period), gathered.recording.space());
        }
    }
    gathered.warn(&mut out);
    let _ = writeln!(out, "{:>9} {:>5}  what it called, each line under its caller", "ms", "%");
    let mut inner = Vec::new();
    printed.lines(&root, 0, &mut out, &mut inner);
    if cpu.json {
        let value = json!({
            "function": wanted.as_ref().map(|wanted| matched(symbols, wanted)),
            "ms": (root.samples * gathered.period) as f64 / 1e6,
            "self_ms": (root.own * gathered.period) as f64 / 1e6,
            "of": gathered.what,
            "sample_loss_ceiling": recording.sample_loss_ceiling(),
            "calls": inner,
        });
        return Ok(format!("{value}\n"));
    }
    Ok(out)
}
