use std::collections::HashMap;
use std::fmt::Write;

use pengvin_probe::facts::Backing;
use serde_json::{Value, json};

use super::text::{ms, percent, size};
use super::whose::{Code, Whose};
use super::{FrameTime, Recording};

const LOAD: u64 = 1 << 0;
const STORE: u64 = 1 << 1;
const L1_TLB_MISS: u64 = 1 << 2;
const L2_TLB_MISS: u64 = 1 << 3;
const L1_TLB_2M: u64 = 1 << 4;
const L1_TLB_1G: u64 = 1 << 5;
const L2_TLB_2M: u64 = 1 << 6;
const L1_MISS: u64 = 1 << 7;
const COMBINED: u64 = 1 << 13;
const LOCKED: u64 = 1 << 15;
const L2_TLB_1G: u64 = 1 << 19;
const L2_MISS: u64 = 1 << 20;

const PAGES_2M: u64 = 0x2000_0000;
const PAGES_64K: u64 = 0x40_0000;
const ASKED_COMBINED: u64 = 0x400;
const ASKED_CARD: u64 = !0x7ff;
const FLAG_CARD: u64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Asker {
    Asked { pages: u8, combined: bool, card: bool },
    Image,
    Process,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Place {
    pub whose: Asker,
    pub backing: u8,
}

fn backing(code: u8) -> &'static str {
    match Backing::from_value(u64::from(code)) {
        Some(Backing::Card) => "on the card: a card buffer mapped into the process",
        Some(Backing::Shared) => "in ram: shared memory",
        Some(Backing::Anonymous) => "in ram: anonymous memory",
        Some(Backing::Heap) => "in ram: the process heap",
        Some(Backing::Stack) => "in ram: a stack",
        Some(Backing::Code) => "in ram: code",
        Some(Backing::File) => "in ram: a file's pages",
        Some(Backing::Reserved) => "reserved, nothing behind it",
        Some(Backing::Other) => "another mapping",
        None => "not in the map taken of the process",
    }
}

impl Place {
    pub fn label(&self) -> String {
        let whose = match self.whose {
            Asker::Asked { pages, combined, card } => {
                let pages = match pages {
                    2 => "2 MB pages",
                    1 => "64 KB pages",
                    _ => "4 KB pages",
                };
                format!("title memory asked as {pages}{}{}", if combined { ", write-combined" } else { "" }, if card { ", for the card to read" } else { ", for the cpu alone" })
            }
            Asker::Image => "the title's image and its globals".to_owned(),
            Asker::Process => "the process's own heaps and stacks".to_owned(),
        };
        format!("{whose} · {}", backing(self.backing))
    }

    pub fn card(&self) -> bool {
        self.backing == Backing::Card as u8
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Touched {
    pub ops: u64,
    pub loads: u64,
    pub stores: u64,
    pub combined: u64,
    pub locked: u64,
    pub l1: u64,
    pub l2: u64,
    pub tlb: u64,
    pub walk: u64,
    pub hits: u64,
    pub huge: u64,
    pub latency: u64,
    pub timed: u64,
}

impl Touched {
    fn add(&mut self, flags: u64, latency: u64, _: u64) {
        self.ops += 1;
        self.loads += u64::from(flags & LOAD != 0);
        self.stores += u64::from(flags & STORE != 0);
        self.combined += u64::from(flags & COMBINED != 0);
        self.locked += u64::from(flags & LOCKED != 0);
        self.l1 += u64::from(flags & LOAD != 0 && flags & L1_MISS != 0);
        self.l2 += u64::from(flags & LOAD != 0 && flags & L2_MISS != 0);
        self.tlb += u64::from(flags & L1_TLB_MISS != 0);
        self.walk += u64::from(flags & L1_TLB_MISS != 0 && flags & L2_TLB_MISS != 0);
        if flags & L1_TLB_MISS == 0 {
            self.hits += 1;
            self.huge += u64::from(flags & (L1_TLB_2M | L1_TLB_1G) != 0);
        } else if flags & L2_TLB_MISS == 0 {
            self.hits += 1;
            self.huge += u64::from(flags & (L2_TLB_2M | L2_TLB_1G) != 0);
        }
        if flags & L1_MISS != 0 && latency > 0 {
            self.latency += latency;
            self.timed += 1;
        }
    }

    fn merge(&mut self, other: &Touched) {
        self.ops += other.ops;
        self.loads += other.loads;
        self.stores += other.stores;
        self.combined += other.combined;
        self.locked += other.locked;
        self.l1 += other.l1;
        self.l2 += other.l2;
        self.tlb += other.tlb;
        self.walk += other.walk;
        self.hits += other.hits;
        self.huge += other.huge;
        self.latency += other.latency;
        self.timed += other.timed;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Counted {
    pub samples: u64,
    pub instructions: u64,
    pub cycles: u64,
    pub misses: u64,
    pub tlb: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Instr {
    samples: u64,
    held: u64,
    ops: u64,
    locked: u64,
    card_loads: u64,
    card_stores: u64,
    ram_misses: u64,
    loads: u64,
    stores: u64,
    weight: u64,
    weights: [u64; 3],
}

const LOCKS: u64 = 8;

impl Instr {
    fn is_locked(&self) -> bool {
        self.locked * LOCKS >= self.ops && self.locked > 0
    }

    fn split(&self, held: u64) -> [u64; 4] {
        if self.is_locked() {
            return [held, 0, 0, 0];
        }
        let part = |weight: u64| (u128::from(held) * u128::from(weight) / u128::from(self.weight.max(1))) as u64;
        [0, part(self.weights[0]), part(self.weights[1]), part(self.weights[2])]
    }

    fn kind(&self) -> String {
        if self.ops == 0 {
            return "an instruction none was followed at".to_owned();
        }
        if self.is_locked() {
            return "a locked instruction".to_owned();
        }
        let share = |count: u64| count * 100 / self.ops.max(1);
        let mut text = if self.loads * 2 >= self.ops {
            "a load".to_owned()
        } else if self.stores * 2 >= self.ops {
            "a store".to_owned()
        } else {
            return "an instruction that touches no memory".to_owned();
        };
        if share(self.card_loads + self.card_stores) >= 5 {
            let _ = write!(text, ", card memory {}% of the times", share(self.card_loads + self.card_stores));
        }
        if share(self.ram_misses) >= 5 {
            let _ = write!(text, ", past the L2 in ram {}%", share(self.ram_misses));
        }
        text
    }
}

#[derive(Clone, Debug, Default)]
pub struct Waits {
    pub function: String,
    pub code: Option<Code>,
    pub took: u64,
    pub ops: u64,
    pub card_loads: u64,
    pub card_stores: u64,
    pub locked: u64,
    pub ram_misses: u64,
    pub stores_to_card: u64,
    pub stores: u64,
    pub hottest: Option<(u64, u64, String)>,
    pub locks_at: Option<u64>,
    pub counted: Counted,
}

impl Waits {
    pub fn waited(&self) -> u64 {
        self.card_loads + self.card_stores + self.locked + self.ram_misses
    }

    pub fn ours(&self) -> u64 {
        self.card_loads + self.card_stores + self.locked
    }
}

#[derive(Default)]
pub struct View {
    pub frames: u64,
    pub ops: u64,
    pub addressed: u64,
    pub kernel: u64,
    pub places: Vec<(Place, Touched, Touched, u64)>,
    pub code: Vec<(Code, Counted)>,
    pub waits: Vec<(Code, [u64; 4])>,
    pub functions: Vec<Waits>,
    pub counted: bool,
    pub mapped: bool,
    pub period: u64,
    instrs: HashMap<u32, std::collections::BTreeMap<u64, Instr>>,
    decoded: super::Quick<(u32, u64), super::limits::cpu::Instruction>,
}

struct Map {
    runs: Vec<(u64, u64, u8)>,
    asks: Vec<(u64, u64, Asker)>,
    images: Vec<(u64, u64)>,
}

impl Map {
    fn read(recording: &Recording, at: u64) -> Self {
        let mut runs = Vec::new();
        if let Some(rows) = recording.table_unsorted("mappings") {
            let get = |name: &str| recording.column("mappings", &rows, name);
            let (taken, address, bytes, backing) = (get("taken"), get("address"), get("bytes"), get("backing"));
            let mut when: HashMap<u64, u64> = HashMap::new();
            for i in 0..rows.len() {
                when.entry(taken[i]).or_insert(rows.t[i]);
            }
            let chosen = when.iter().min_by_key(|&(&taken, &t)| (t.abs_diff(at), taken)).map(|(&taken, _)| taken);
            for i in (0..rows.len()).filter(|&i| Some(taken[i]) == chosen) {
                runs.push((address[i], address[i] + bytes[i], backing[i] as u8));
            }
            runs.sort_unstable();
        }
        let mut asks: Vec<(u64, u64, Asker)> = Vec::new();
        if let Some(rows) = recording.table("title memory", 0, u64::MAX) {
            let get = |name: &str| recording.column("title memory", &rows, name);
            let (address, bytes, protection, kind, flags) = (get("address"), get("bytes"), get("protection"), get("kind"), get("flags"));
            for i in 0..rows.len() {
                if address[i] == 0 || bytes[i] == 0 {
                    continue;
                }
                let pages = match (kind[i] & PAGES_2M != 0, kind[i] & PAGES_64K != 0) {
                    (true, true) => 1,
                    (true, false) => 2,
                    _ => 0,
                };
                let whose = Asker::Asked { pages, combined: protection[i] & ASKED_COMBINED != 0, card: flags[i] & FLAG_CARD != 0 || protection[i] & ASKED_CARD != 0 };
                let (from, to) = (address[i], address[i] + bytes[i]);
                let mut kept = Vec::with_capacity(asks.len() + 2);
                for &(start, end, old) in &asks {
                    if end <= from || start >= to {
                        kept.push((start, end, old));
                        continue;
                    }
                    if start < from {
                        kept.push((start, from, old));
                    }
                    if end > to {
                        kept.push((to, end, old));
                    }
                }
                kept.push((from, to, whose));
                asks = kept;
            }
            asks.sort_unstable();
        }
        let images = recording.images.iter().map(|&(base, size, _)| (base, base + size)).collect();
        Self { runs, asks, images }
    }

    fn whose(&self, address: u64) -> Asker {
        let at = self.asks.partition_point(|&(start, ..)| start <= address);
        if let Some(&(_, end, whose)) = at.checked_sub(1).and_then(|at| self.asks.get(at))
            && address < end
        {
            return whose;
        }
        if self.images.iter().any(|&(base, end)| address >= base && address < end) {
            return Asker::Image;
        }
        Asker::Process
    }

    fn backing(&self, address: u64) -> u8 {
        let at = self.runs.partition_point(|&(start, ..)| start <= address);
        match at.checked_sub(1).and_then(|at| self.runs.get(at)) {
            Some(&(_, end, backing)) if address < end => backing,
            _ => u8::MAX,
        }
    }

    fn place(&self, address: u64) -> Place {
        Place { whose: self.whose(address), backing: self.backing(address) }
    }

    fn mapped(&self) -> HashMap<Place, u64> {
        let mut out: HashMap<Place, u64> = HashMap::new();
        for &(start, end, backing) in &self.runs {
            let mut at = start;
            let mut index = self.asks.partition_point(|&(_, ask_end, _)| ask_end <= start);
            while at < end {
                let (upto, whose) = match self.asks.get(index) {
                    Some(&(ask_start, ask_end, whose)) if ask_start <= at => {
                        index += 1;
                        (ask_end.min(end), whose)
                    }
                    Some(&(ask_start, ..)) if ask_start < end => (ask_start, self.plain(at)),
                    _ => (end, self.plain(at)),
                };
                *out.entry(Place { whose, backing }).or_default() += upto - at;
                at = upto;
            }
        }
        out
    }

    fn plain(&self, address: u64) -> Asker {
        if self.images.iter().any(|&(base, end)| address >= base && address < end) { Asker::Image } else { Asker::Process }
    }
}

const KERNEL: u64 = 0xffff_8000_0000_0000;
const LONGEST: u64 = 15;

pub fn view(recording: &Recording, inside: &[FrameTime]) -> View {
    let (Some(first), Some(last)) = (inside.first(), inside.last()) else {
        return View::default();
    };
    let (from, to) = (first.at, last.at + last.took);
    let symbols = recording.symbols();
    let whose = Whose::of(symbols);
    let period = recording.period();
    let map = Map::read(recording, from + (to - from) / 2);
    let mut out = View { frames: inside.len() as u64, mapped: !map.runs.is_empty(), period, ..View::default() };
    let code_of = |function: u32| whose.of_function.get(function as usize).copied().unwrap_or(Code::Libs);

    let counted = recording.counted_by(from, to, |_, path| Some(symbols.path_function.get(path as usize).copied().unwrap_or(u32::MAX)));
    let mut by_code: HashMap<Code, Counted> = HashMap::new();
    let mut functions: HashMap<u32, Waits> = HashMap::new();
    for (&function, found) in &counted {
        let into = by_code.entry(code_of(function)).or_default();
        into.samples += found[0];
        into.instructions += found[1];
        into.cycles += found[2];
        into.misses += found[3];
        into.tlb += found[4];
        let waits = functions.entry(function).or_default();
        waits.took += found[0] * period;
        waits.counted = Counted { samples: found[0], instructions: found[1], cycles: found[2], misses: found[3], tlb: found[4] };
    }
    out.counted = by_code.values().any(|counted| counted.cycles > 0);
    out.code = by_code.into_iter().collect();
    out.code.sort_by_key(|&(code, counted)| (std::cmp::Reverse(counted.samples), code));

    let mut instrs: HashMap<u32, std::collections::BTreeMap<u64, Instr>> = HashMap::new();
    let place_of = |frame: u64| -> Option<(u32, u64)> {
        let function = symbols.frame_function.get(frame as usize).copied().filter(|&function| function != u32::MAX)?;
        Some((function, symbols.frame_rva.get(frame as usize).copied().unwrap_or(0)))
    };
    for (id, instruction) in super::limits::cpu::instructions(recording) {
        if let Some(site) = place_of(id.into()) {
            out.decoded.insert(site, instruction);
        }
    }
    for (frame, samples) in recording.sampled_at(from, to) {
        if let Some((function, rva)) = place_of(u64::from(frame)) {
            instrs.entry(function).or_default().entry(rva).or_default().samples += samples;
        }
    }
    let rows = recording.rows_between("ops", from, to);
    let get = |name: &str| recording.column("ops", &rows, name);
    let (frames, latencies, flags, addresses, retires, waited) = (get("frame"), get("latency"), get("flags"), get("address"), get("retire"), get("waited"));
    let mut places: HashMap<Place, (Touched, Touched)> = HashMap::new();
    for i in 0..rows.len() {
        let flag = flags[i];
        let address = addresses.get(i).copied().unwrap_or(0);
        out.ops += 1;
        let at = place_of(frames[i]);
        let function = at.map_or(u32::MAX, |(function, _)| function);
        let waits = functions.entry(function).or_default();
        waits.ops += 1;
        let touches = flag & (LOAD | STORE) != 0 && address != 0;
        if touches && address >= KERNEL {
            out.kernel += 1;
        }
        let place = (touches && address < KERNEL).then(|| map.place(address));
        if let Some(place) = place {
            out.addressed += 1;
            let both = places.entry(place).or_default();
            let into = if matches!(code_of(function), Code::Title | Code::Injected) { &mut both.0 } else { &mut both.1 };
            into.add(flag, latencies[i], 0);
            if flag & STORE != 0 {
                waits.stores += 1;
                waits.stores_to_card += u64::from(place.card());
            }
        }
        if let Some((function, rva)) = at {
            let instr = instrs.entry(function).or_default().entry(rva).or_default();
            instr.ops += 1;
            instr.loads += u64::from(flag & LOAD != 0);
            instr.stores += u64::from(flag & STORE != 0);
            let on_card = place.is_some_and(|place| place.card());
            let own = 1 + retires[i].saturating_sub(waited.get(i).copied().unwrap_or(0));
            instr.weight += own;
            if flag & LOCKED != 0 {
                instr.locked += 1;
            } else if on_card && flag & STORE != 0 {
                instr.card_stores += 1;
                instr.weights[1] += own;
            } else if on_card {
                instr.card_loads += 1;
                instr.weights[0] += own;
            } else if flag & LOAD != 0 && flag & L2_MISS != 0 {
                instr.ram_misses += 1;
                instr.weights[2] += own;
            }
        }
    }
    let mut by_owner: HashMap<Code, [u64; 4]> = HashMap::new();
    for (&function, list) in &mut instrs {
        let mut before: Option<u64> = None;
        let rvas: Vec<u64> = list.keys().copied().collect();
        for rva in rvas {
            let (samples, ops) = list.get(&rva).map_or((0, 0), |instr| (instr.samples, instr.ops));
            if samples > 0 {
                let onto = before.filter(|&before| {
                    out.decoded.get(&(function, before)).map_or(rva - before <= LONGEST, |code| code.linear && rva - before == code.bytes)
                }).or((ops > 0).then_some(rva));
                if let Some(instr) = onto.and_then(|onto| list.get_mut(&onto)) {
                    instr.held += samples;
                }
            }
            if ops > 0 {
                before = Some(rva);
            }
        }
        let Some(waits) = functions.get_mut(&function) else {
            continue;
        };
        let start = symbols.function_start.get(function as usize).copied().unwrap_or(0);
        waits.locks_at = list.iter().filter(|(_, instr)| instr.is_locked()).max_by_key(|(_, instr)| instr.ops).map(|(&rva, _)| rva.saturating_sub(start));
        for (&rva, instr) in list.iter().filter(|(_, instr)| instr.held > 0 && instr.ops > 0) {
            let [locked, card_loads, card_stores, ram_misses] = instr.split(instr.held * period);
            waits.locked += locked;
            waits.card_loads += card_loads;
            waits.card_stores += card_stores;
            waits.ram_misses += ram_misses;
            if waits.hottest.as_ref().is_none_or(|(_, held, _)| instr.held * period > *held) {
                waits.hottest = Some((rva.saturating_sub(start), instr.held * period, instr.kind()));
            }
        }
        let sums = by_owner.entry(code_of(function)).or_default();
        for (into, took) in sums.iter_mut().zip([waits.locked, waits.card_loads, waits.card_stores, waits.ram_misses]) {
            *into += took;
        }
    }
    out.waits = by_owner.into_iter().collect();
    out.waits.sort_by_key(|&(code, _)| code);
    out.instrs = instrs;
    let mapped = map.mapped();
    let mut all: HashMap<Place, (Touched, Touched, u64)> = HashMap::new();
    for (place, (title, others)) in places {
        let into = all.entry(place).or_default();
        into.0.merge(&title);
        into.1.merge(&others);
    }
    for (place, bytes) in mapped {
        if matches!(place.whose, Asker::Asked { .. }) || all.contains_key(&place) {
            all.entry(place).or_default().2 += bytes;
        }
    }
    out.places = all.into_iter().map(|(place, (title, others, bytes))| (place, title, others, bytes)).collect();
    out.places.sort_by_key(|&(place, title, others, bytes)| (std::cmp::Reverse(title.ops), std::cmp::Reverse(others.ops), std::cmp::Reverse(bytes), place));
    out.functions = functions
        .into_iter()
        .filter(|(_, waits)| waits.ops > 0 && waits.took > 0)
        .map(|(function, mut waits)| {
            waits.function = if function == u32::MAX { "?".to_owned() } else { symbols.short(function) };
            waits.code = Some(code_of(function));
            waits
        })
        .collect();
    out.functions.sort_by(|a, b| b.ours().cmp(&a.ours()).then_with(|| b.waited().cmp(&a.waited())).then_with(|| a.function.cmp(&b.function)));
    out
}

fn rate(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "-".to_owned();
    }
    let share = part as f64 * 100.0 / whole as f64;
    if share >= 10.0 { format!("{share:.0}%") } else { format!("{share:.1}%") }
}

fn per_thousand(part: u64, whole: u64) -> String {
    if whole == 0 { "-".to_owned() } else { format!("{:.1}", part as f64 * 1000.0 / whole as f64) }
}

fn places_table(out: &mut String, title: &str, rows: &[(Place, Touched, u64)], whole: u64, limit: usize) {
    if whole == 0 {
        return;
    }
    let _ = writeln!(out, "{title}");
    let _ = writeln!(out, "  {:>6} {:>7} {:>6} {:>7} {:>7} {:>8} {:>6} {:>6} {:>9}  where", "share", "stores", "wc", "L1 miss", "L2 miss", "tlb miss", "walks", "2 MB", "mapped");
    for (place, touched, bytes) in rows.iter().filter(|(_, touched, _)| touched.ops * 1000 >= whole).take(limit) {
        let _ = writeln!(
            out,
            "  {:>6} {:>7} {:>6} {:>7} {:>7} {:>8} {:>6} {:>6} {:>9}  {}",
            percent(touched.ops, whole),
            rate(touched.stores, touched.ops),
            rate(touched.combined, touched.ops),
            rate(touched.l1, touched.loads),
            rate(touched.l2, touched.loads),
            rate(touched.tlb, touched.ops),
            rate(touched.walk, touched.ops),
            rate(touched.huge, touched.hits),
            if *bytes > 0 { size(*bytes) } else { String::new() },
            place.label()
        );
    }
}

impl View {
    pub fn waited_by(&self, code: Code) -> [u64; 4] {
        self.waits.iter().find(|(known, _)| *known == code).map_or([0; 4], |&(_, waits)| waits)
    }

    pub fn cpu_of(&self, code: Code) -> u64 {
        self.code.iter().find(|(known, _)| *known == code).map_or(0, |(_, counted)| counted.samples * self.period)
    }

    pub fn text(&self, limit: usize) -> String {
        let mut out = String::new();
        if self.frames == 0 {
            return out;
        }
        let frames = self.frames;
        if self.counted {
            let _ = writeln!(out, "how each code runs, on every thread together: the processor's counters, read at every sample");
            let _ = writeln!(out, "  {:>8} {:>6} {:>12} {:>12}  code", "cpu ms", "ipc", "cache misses", "tlb misses");
            let _ = writeln!(out, "  {:>8} {:>6} {:>12} {:>12}", "a frame", "", "/1000 instr", "/1000 instr");
            for (code, counted) in self.code.iter().filter(|(_, counted)| counted.cycles > 0) {
                let _ = writeln!(
                    out,
                    "  {:>8} {:>6.2} {:>12} {:>12}  {}",
                    ms(counted.samples * self.period / frames),
                    counted.instructions as f64 / counted.cycles.max(1) as f64,
                    per_thousand(counted.misses, counted.instructions),
                    per_thousand(counted.tlb, counted.instructions),
                    code.name()
                );
            }
        }
        if self.ops == 0 {
            let _ = writeln!(out, "no instruction was followed to its data: run with --set profiling.ops=true, on an AMD processor, with the kernel helper");
            return out;
        }
        let title: Vec<(Place, Touched, u64)> = self.places.iter().map(|&(place, title, _, bytes)| (place, title, bytes)).collect();
        let mut others: Vec<(Place, Touched, u64)> = self.places.iter().map(|&(place, _, others, bytes)| (place, others, bytes)).collect();
        others.sort_by_key(|&(place, touched, _)| (std::cmp::Reverse(touched.ops), place));
        let whole = |rows: &[(Place, Touched, u64)]| rows.iter().map(|(_, touched, _)| touched.ops).sum::<u64>();
        let _ = writeln!(out, "{} instructions followed to retirement; {} read or wrote the process's memory, {} the kernel's", self.ops, self.addressed, self.kernel);
        places_table(&mut out, &format!("where the data lives that the title's code and our stubs in it read and write: {} accesses", whole(&title)), &title, whole(&title), limit);
        places_table(&mut out, &format!("where the data lives that our runtime, the driver and the libraries read and write: {} accesses", whole(&others)), &others, whole(&others), limit.min(8));
        if !self.mapped {
            let _ = writeln!(out, "  this recording took no map of the process: where each address lives is not known");
        }
        let _ = writeln!(out, "  stores, wc: of its accesses, writes and write-combined ones · L1 and L2 miss: of its loads · tlb miss: missed the first tlb · walks: missed both · 2 MB: of the tlb hits, through a large page");
        let waiting: Vec<(Code, [u64; 4])> = self.waits.iter().copied().filter(|(code, waits)| *code != Code::Kernel && waits.iter().sum::<u64>() > 0).collect();
        if !waiting.is_empty() {
            let _ = writeln!(out, "cpu time held at an instruction that waits on memory, a frame, on every thread together");
            let _ = writeln!(out, "  {:>8} {:>8} {:>10} {:>11} {:>10}  code", "cpu ms", "locked", "card loads", "card stores", "ram misses");
            for (code, [locked, card_loads, card_stores, ram_misses]) in &waiting {
                let _ = writeln!(
                    out,
                    "  {:>8} {:>8} {:>10} {:>11} {:>10}  {}",
                    ms(self.cpu_of(*code) / frames),
                    ms(locked / frames),
                    ms(card_loads / frames),
                    ms(card_stores / frames),
                    ms(ram_misses / frames),
                    code.name()
                );
            }
        }
        let shown: Vec<&Waits> = self.functions.iter().filter(|waits| waits.code != Some(Code::Kernel) && waits.ours() * 20 >= waits.took.max(1) && waits.ours() / frames >= 5_000).take(limit).collect();
        if !shown.is_empty() {
            let _ = writeln!(out, "the functions held longest by a locked instruction or by card memory");
            let _ = writeln!(out, "  {:>8} {:>8} {:>10} {:>11} {:>10} {:>5}  function · the instruction it is held at longest", "cpu ms", "locked", "card loads", "card stores", "ram misses", "ipc");
            for waits in shown {
                let ipc = if waits.counted.cycles > 0 { format!("{:.2}", waits.counted.instructions as f64 / waits.counted.cycles as f64) } else { String::new() };
                let hottest = waits.hottest.as_ref().map_or_else(String::new, |(offset, held, kind)| format!(" · +{offset:#x} {kind}: {} of its time", percent(*held, waits.took)));
                let to_card = if waits.stores > 0 && waits.stores_to_card * 20 >= waits.stores { format!(" · {} of its stores go to card memory", rate(waits.stores_to_card, waits.stores)) } else { String::new() };
                let locks = waits.locks_at.map_or_else(String::new, |offset| format!(" · a locked instruction at +{offset:#x}"));
                let _ = writeln!(
                    out,
                    "  {:>8} {:>8} {:>10} {:>11} {:>10} {:>5}  {}{hottest}{locks}{to_card}",
                    ms(waits.took / frames),
                    ms(waits.locked / frames),
                    ms(waits.card_loads / frames),
                    ms(waits.card_stores / frames),
                    ms(waits.ram_misses / frames),
                    ipc,
                    waits.function
                );
            }
        }
        let _ = writeln!(out, "  held: time attributed to a nearby tagged instruction; sampling skid makes this an estimate");
        let _ = writeln!(out, "  locked: an instruction with the lock prefix, which first drains every write before it, the write-combined ones to card memory included · ram misses: loads that left the L2");
        out
    }

    pub fn json(&self) -> Value {
        let frames = self.frames.max(1) as f64;
        let touched = |touched: &Touched| {
            json!({
                "accesses": touched.ops,
                "loads": touched.loads,
                "stores": touched.stores,
                "write_combined": touched.combined,
                "locked": touched.locked,
                "l1_misses": touched.l1,
                "l2_misses": touched.l2,
                "tlb_misses": touched.tlb,
                "page_walks": touched.walk,
                "through_large_pages": touched.huge,
                "tlb_hits": touched.hits,
                "miss_cycles": (touched.timed > 0).then(|| touched.latency as f64 / touched.timed as f64),
            })
        };
        json!({
            "frames": self.frames,
            "instructions_followed": self.ops,
            "with_an_address": self.addressed,
            "in_the_kernel": self.kernel,
            "code": self.code.iter().map(|(code, counted)| json!({
                "code": code.name(),
                "cpu_ms_a_frame": (counted.samples * self.period) as f64 / frames / 1e6,
                "ipc": (counted.cycles > 0).then(|| counted.instructions as f64 / counted.cycles as f64),
                "cache_misses_per_1000_instructions": (counted.instructions > 0).then(|| counted.misses as f64 * 1000.0 / counted.instructions as f64),
                "tlb_misses_per_1000_instructions": (counted.instructions > 0).then(|| counted.tlb as f64 * 1000.0 / counted.instructions as f64),
                "held_ms_a_frame": {
                    "locked": self.waited_by(*code)[0] as f64 / frames / 1e6,
                    "card_loads": self.waited_by(*code)[1] as f64 / frames / 1e6,
                    "card_stores": self.waited_by(*code)[2] as f64 / frames / 1e6,
                    "ram_misses": self.waited_by(*code)[3] as f64 / frames / 1e6,
                },
            })).collect::<Vec<_>>(),
            "places": self.places.iter().map(|(place, title, others, bytes)| json!({
                "where": place.label(),
                "mapped_bytes": bytes,
                "by_the_title": touched(title),
                "by_ours": touched(others),
            })).collect::<Vec<_>>(),
            "functions": self.functions.iter().filter(|waits| waits.waited() > 0).take(200).map(|waits| json!({
                "function": waits.function,
                "code": waits.code.map(Code::name),
                "cpu_ms_a_frame": waits.took as f64 / frames / 1e6,
                "card_loads_ms_a_frame": waits.card_loads as f64 / frames / 1e6,
                "card_stores_ms_a_frame": waits.card_stores as f64 / frames / 1e6,
                "locked_ms_a_frame": waits.locked as f64 / frames / 1e6,
                "ram_misses_ms_a_frame": waits.ram_misses as f64 / frames / 1e6,
                "stores_to_card_share": (waits.stores > 0).then(|| waits.stores_to_card as f64 / waits.stores as f64),
                "ipc": (waits.counted.cycles > 0).then(|| waits.counted.instructions as f64 / waits.counted.cycles as f64),
                "locked_instruction_at": waits.locks_at,
                "held_longest_at": waits.hottest.as_ref().map(|(offset, held, kind)| json!({"offset": offset, "ms_a_frame": *held as f64 / frames / 1e6, "what": kind})),
            })).collect::<Vec<_>>(),
        })
    }
}

pub fn instructions(recording: &Recording, inside: &[FrameTime], name: &str, limit: usize, as_json: bool) -> Result<String, String> {
    let symbols = recording.symbols();
    let wanted = super::cpu::matching(symbols, name)?;
    let view = view(recording, inside);
    let frames = view.frames.max(1);
    let mut found: Vec<(u32, u64)> = view
        .instrs
        .iter()
        .filter(|(function, _)| wanted.get(**function as usize).copied().unwrap_or(false))
        .map(|(&function, list)| (function, list.values().map(|instr| instr.samples).sum::<u64>()))
        .filter(|&(_, samples)| samples > 0)
        .collect();
    found.sort_by_key(|&(function, samples)| (std::cmp::Reverse(samples), function));
    if found.is_empty() {
        return Err(format!("no sample landed in a function with {name} in its name here"));
    }
    let mut out = String::new();
    let mut values = Vec::new();
    for &(function, samples) in found.iter().take(limit.max(1)) {
        let list = &view.instrs[&function];
        let start = symbols.function_start.get(function as usize).copied().unwrap_or(0);
        let _ = writeln!(out, "{} · {} ms of cpu a frame", symbols.short(function), ms(samples * view.period / frames));
        let _ = writeln!(out, "  {:>8} {:>8} {:>8} {:>7}  what the instructions followed there did", "at", "sampled", "held", "ms");
        let mut rows = Vec::new();
        for (&rva, instr) in list.iter().filter(|(_, instr)| (instr.samples.max(instr.held)) * 200 >= samples) {
            let mut did = Vec::new();
            if instr.ops > 0 {
                let part = |count: u64, what: &str| (count > 0).then(|| format!("{what} {}", percent(count, instr.ops)));
                did.extend([part(instr.loads, "loads"), part(instr.card_loads, "from card memory"), part(instr.stores, "stores"), part(instr.card_stores, "to card memory"), part(instr.ram_misses, "left the L2")].into_iter().flatten());
                if instr.is_locked() {
                    did.insert(0, "a locked instruction".to_owned());
                }
            }
            let _ = writeln!(
                out,
                "  {:>8} {:>8} {:>8} {:>7}  {}",
                format!("+{:#x}", rva.saturating_sub(start)),
                percent(instr.samples, samples),
                percent(instr.held, samples),
                ms(instr.held * view.period / frames),
                if instr.ops == 0 { "none followed".to_owned() } else { format!("{} followed: {}", instr.ops, if did.is_empty() { "no memory touched".to_owned() } else { did.join(" · ") }) }
            );
            let code = view.decoded.get(&(function, rva));
            let feeds = code.and_then(|op| view.decoded.get(&(function, rva.checked_add(op.bytes)?)).map(|next| op.feeds(next)));
            if let Some(op) = code {
                let note = if feeds == Some(true) { " · writes a register read by the next instruction" } else { "" };
                let _ = writeln!(out, "  {:>35}  {}{note}", "", op.text);
            }
            rows.push(json!({"offset": rva.saturating_sub(start), "asm":code.map(|op| &op.text), "memory_operand_bytes":code.map(|op| op.access), "vector_source_bits":code.map(|op| op.vector), "feeds_next":feeds, "sampled": instr.samples, "held": instr.held, "followed": instr.ops, "locked": instr.locked, "loads": instr.loads, "stores": instr.stores, "card_loads": instr.card_loads, "card_stores": instr.card_stores, "ram_misses": instr.ram_misses}));
        }
        values.push(json!({"function": symbols.short(function), "cpu_ms_a_frame": (samples * view.period) as f64 / frames as f64 / 1e6, "instructions": rows}));
    }
    let _ = writeln!(out, "sampled: where the samples landed · held: estimate using nearby tagged instructions, not measured stalls");
    if found.len() > limit.max(1) {
        let _ = writeln!(out, "{} more functions match: -n shows them", found.len() - limit.max(1));
    }
    Ok(if as_json { format!("{}\n", Value::Array(values)) } else { out })
}
