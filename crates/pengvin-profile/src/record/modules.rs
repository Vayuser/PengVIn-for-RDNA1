use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::AcqRel;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use gimli::UnwindContext;
use pengvin_loader::TitleFrames;

use super::unwind::{Cfi, Fail, Registers, frame_pointer, leaf};
use crate::format::Rows;
use crate::names::Names;
use crate::schema::{self, MODULE_ELF, MODULE_KERNEL, MODULE_OTHER, MODULE_THUNKS, MODULE_TITLE};
use crate::symbols::{Downloads, Elf};

const RESCAN: Duration = Duration::from_millis(250);
const RESCAN_MOST: Duration = Duration::from_secs(8);
const DEEPEST: usize = 192;
const FETCHERS: usize = 8;
const LAST_FETCHES: Duration = Duration::from_secs(5);
const LAST_KILLS: Duration = Duration::from_secs(1);

enum Code {
    Elf { bias: u64, file: Arc<ElfFile> },
    Title(TitleFrames),
    Thunks,
    Ours { site: u64 },
    Kernel(Arc<Vec<(u64, String)>>),
    Other,
}

struct ElfFile {
    data: &'static [u8],
    loads: Vec<(u64, u64, u64)>,
    cfi: OnceLock<Option<Cfi>>,
    symbols: OnceLock<Option<Elf>>,
    apart: OnceLock<Option<Elf>>,
    asked: AtomicBool,
}

impl ElfFile {
    fn open(path: &Path) -> Option<Self> {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len() as usize;
        if len == 0 {
            return None;
        }
        // SAFETY: a private read-only mapping of the whole file, kept for the life of the recorder.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            return None;
        }
        // SAFETY: the mapping above, never unmapped.
        let data: &'static [u8] = unsafe { std::slice::from_raw_parts(map.cast(), len) };
        let loads = crate::symbols::loads(data)?;
        Some(Self { data, loads, cfi: OnceLock::new(), symbols: OnceLock::new(), apart: OnceLock::new(), asked: AtomicBool::new(false) })
    }

    fn cfi(&self) -> Option<&Cfi> {
        self.cfi.get_or_init(|| Cfi::parse(self.data)).as_ref()
    }

    fn symbols(&self) -> Option<&Elf> {
        self.symbols.get_or_init(|| Elf::parse(self.data)).as_ref()
    }

    fn apart(&self, downloads: &Downloads) -> Option<&Elf> {
        self.apart.get_or_init(|| self.symbols().filter(|symbols| symbols.stripped).and_then(|symbols| symbols.apart(downloads))).as_ref()
    }
}

fn executable(line: &str) -> Option<(u64, u64, u64, &str)> {
    let mut fields = line.splitn(6, ' ');
    let (range, perms, offset) = (fields.next()?, fields.next()?, fields.next()?);
    if !perms.contains('x') {
        return None;
    }
    let path = fields.nth(2).unwrap_or_default().trim();
    let (start, end) = range.split_once('-')?;
    Some((u64::from_str_radix(start, 16).ok()?, u64::from_str_radix(end, 16).ok()?, u64::from_str_radix(offset, 16).ok()?, path))
}

fn open(path: &str) -> Option<Arc<ElfFile>> {
    ElfFile::open(Path::new(path.trim_end_matches(" (deleted)"))).map(Arc::new)
}

#[derive(Default)]
struct Fetched {
    left: Mutex<usize>,
    moved: Condvar,
    downloads: Downloads,
}

impl Fetched {
    fn settle(&self, within: Duration) {
        let left = self.left.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.moved.wait_timeout_while(left, within, |left| *left > 0));
    }
}

struct Fetching {
    queue: Sender<Arc<ElfFile>>,
    fetched: Arc<Fetched>,
}

impl Fetching {
    fn start() -> Self {
        let (queue, asked) = channel::<Arc<ElfFile>>();
        let (asked, fetched) = (Arc::new(Mutex::new(asked)), Arc::new(Fetched::default()));
        for _ in 0..FETCHERS {
            let (asked, fetched) = (asked.clone(), fetched.clone());
            let _ = std::thread::Builder::new().name("pengvin-debuginfo".to_owned()).spawn(move || {
                loop {
                    let file = asked.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(file) = file else {
                        break;
                    };
                    file.apart(&fetched.downloads);
                    *fetched.left.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
                    fetched.moved.notify_all();
                }
            });
        }
        Self { queue, fetched }
    }

    fn ask(&self, file: &Arc<ElfFile>) {
        if file.asked.swap(true, AcqRel) {
            return;
        }
        *self.fetched.left.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        if self.queue.send(file.clone()).is_err() {
            *self.fetched.left.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        }
    }

    fn end(&self) {
        self.fetched.settle(LAST_FETCHES);
        self.fetched.downloads.close();
        self.fetched.settle(LAST_KILLS);
    }
}

struct Module {
    id: u32,
    start: u64,
    end: u64,
    name: String,
    code: Code,
}

struct Map {
    pid: i32,
    list: Vec<Module>,
    files: HashMap<PathBuf, Option<Arc<ElfFile>>>,
    scanned: Option<Instant>,
    rescan: Duration,
    next: u32,
    main: Option<u64>,
    rows: Rows,
    loader: Sender<Arc<ElfFile>>,
    fetching: Fetching,
}

impl Map {
    fn add(&mut self, start: u64, end: u64, name: String, path: &str, kind: u64, code: Code) {
        let id = self.next;
        self.next += 1;
        self.rows.row(&[u64::from(id), kind, start, end - start], &[path]);
        self.list.retain(|module| module.end <= start || module.start >= end || matches!(module.code, Code::Title(_) | Code::Thunks | Code::Ours { .. }));
        if self.list.iter().any(|module| module.start < end && start < module.end) {
            return;
        }
        let at = self.list.partition_point(|module| module.start < start);
        self.list.insert(at, Module { id, start, end, name, code });
    }

    fn scan(&mut self, maps: &str) {
        self.scanned = Some(Instant::now());
        let before = self.next;
        self.read(maps);
        self.rescan = if self.next == before { (self.rescan * 2).min(RESCAN_MOST) } else { RESCAN };
    }

    fn unopened(&self, maps: &str) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = maps
            .lines()
            .filter_map(executable)
            .filter(|&(start, end, _, path)| path.starts_with('/') && !self.list.iter().any(|module| module.start <= start && end <= module.end))
            .map(|(.., path)| PathBuf::from(path))
            .filter(|path| !self.files.contains_key(path))
            .collect();
        paths.sort_unstable();
        paths.dedup();
        paths
    }

    fn read(&mut self, maps: &str) {
        for (start, end, offset, path) in maps.lines().filter_map(executable) {
            if self.list.iter().any(|module| module.start <= start && end <= module.end) {
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or(path).trim_end_matches(" (deleted)").to_owned();
            if path.starts_with('/') {
                let file = self.files.entry(PathBuf::from(path)).or_insert_with(|| open(path)).clone();
                let bias = file.as_ref().and_then(|file| crate::symbols::bias(&file.loads, start, offset));
                if let (Some(bias), Some(file)) = (bias, file) {
                    let _ = self.loader.send(file.clone());
                    self.add(start, end, name, path, MODULE_ELF, Code::Elf { bias, file });
                    continue;
                }
            }
            let shown = if path.is_empty() { "[anonymous code]" } else { path };
            let name = if name.is_empty() { "[anonymous code]".to_owned() } else { name };
            self.add(start, end, name, shown, MODULE_OTHER, Code::Other);
        }
    }

    fn at(&self, pc: u64) -> Option<&Module> {
        let at = self.list.partition_point(|module| module.start <= pc).checked_sub(1)?;
        (pc < self.list[at].end).then(|| &self.list[at])
    }

    fn stale(&self) -> bool {
        self.scanned.is_none_or(|scanned| scanned.elapsed() >= self.rescan)
    }
}

#[derive(Default)]
struct Interned {
    frames: HashMap<u64, u32>,
    frame_functions: Vec<u32>,
    functions: HashMap<(u32, u64), u32>,
    stacks: HashMap<(u32, u32), u32>,
    self_samples: HashMap<u32, u64>,
    waiting: Vec<(u32, u64)>,
    decoded: Vec<bool>,
    instructions: Vec<(u32, u64)>,
}

struct Tables {
    interned: Interned,
    frame_rows: Rows,
    function_rows: (u32, Rows),
    stack_rows: (u32, Rows),
}

pub struct Modules {
    map: RwLock<Map>,
    scanning: Mutex<()>,
    tables: std::sync::Mutex<Tables>,
    names: Names,
    sites: Mutex<Vec<(u32, u64)>>,
}

pub struct Walker {
    ctx: UnwindContext<usize>,
    walked: Vec<u64>,
}

impl Walker {
    pub fn new() -> Self {
        Self { ctx: UnwindContext::new(), walked: Vec::new() }
    }
}

impl Modules {
    pub fn new(pid: i32, names: Names) -> Self {
        let (loader, files) = channel::<Arc<ElfFile>>();
        let _ = std::thread::Builder::new().name("pengvin-symbols".to_owned()).spawn(move || {
            for file in files {
                file.symbols();
            }
        });
        let mut rows = Rows::new(&schema::MODULES);
        rows.row(&[0, MODULE_OTHER, 0, 0], &["[unknown]"]);
        Self {
            scanning: Mutex::new(()),
            map: RwLock::new(Map { pid, list: Vec::new(), files: HashMap::new(), scanned: None, rescan: RESCAN, next: 1, main: None, rows, loader, fetching: Fetching::start() }),
            tables: std::sync::Mutex::new(Tables {
                interned: Interned::default(),
                frame_rows: Rows::new(&schema::FRAMES),
                function_rows: (0, Rows::new(&schema::FUNCTIONS)),
                stack_rows: (schema::FIRST_STACK as u32, Rows::new(&schema::STACKS)),
            }),
            names,
            sites: Mutex::new(Vec::new()),
        }
    }

    pub fn site(&self, returns_to: u64) -> u32 {
        let pc = returns_to.wrapping_sub(1);
        let frame = self.frame(pc);
        self.sites.lock().unwrap_or_else(|e| e.into_inner()).push((frame, pc));
        frame
    }

    fn placed(&self, map: &Map) -> Rows {
        let mut rows = Rows::new(&schema::NAMES);
        let sites = std::mem::take(&mut *self.sites.lock().unwrap_or_else(|e| e.into_inner()));
        let mut by: Vec<(*const ElfFile, &ElfFile, Vec<(u64, u32)>)> = Vec::new();
        for (frame, pc) in sites {
            let Some(Code::Elf { bias, file }) = map.at(pc).map(|found| &found.code) else {
                continue;
            };
            let at = (pc.wrapping_sub(*bias), frame);
            match by.iter_mut().find(|(known, ..)| *known == Arc::as_ptr(file)) {
                Some((.., wanted)) => wanted.push(at),
                None => by.push((Arc::as_ptr(file), file, vec![at])),
            }
        }
        for (_, file, wanted) in by {
            let addresses: Vec<u64> = wanted.iter().map(|&(address, _)| address).collect();
            let found = super::lines::lines(file.data, &addresses);
            for (address, frame) in wanted {
                if let Some(line) = found.get(&address) {
                    rows.row(&[super::drain::NAME_SITE, u64::from(frame)], &[line]);
                }
            }
        }
        rows
    }

    pub fn title(&self, base: u64, path: &str) {
        let Some(frames) = TitleFrames::read(Path::new(path), base) else {
            return;
        };
        let size = frames.size();
        let name = Path::new(path).file_name().map_or_else(|| path.to_owned(), |name| name.to_string_lossy().into_owned());
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        let name = if map.main.is_none() { "title".to_owned() } else { name };
        map.main.get_or_insert(base);
        map.list.retain(|module| module.end <= base || module.start >= base + size);
        map.add(base, base + size, name, path, MODULE_TITLE, Code::Title(frames));
    }

    pub fn kernel(&self, symbols: Vec<(u64, String)>) {
        let Some(&(first, _)) = symbols.first() else {
            return;
        };
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        map.add(first, u64::MAX, "kernel".to_owned(), "[kernel]", MODULE_KERNEL, Code::Kernel(Arc::new(symbols)));
    }

    pub fn thunks(&self, start: u64, len: u64) {
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        map.list.retain(|module| module.end <= start || module.start >= start + len);
        map.add(start, start + len, "probe thunks".to_owned(), "[probe thunks]", MODULE_THUNKS, Code::Thunks);
    }

    pub fn code(&self, start: u64, len: u64, site: u64, what: &str) {
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        let name = match map.at(site) {
            Some(Module { start, name, code: Code::Title(frames), .. }) => {
                let begin = frames.function(site).map_or((site - start) as u32, |(begin, _)| begin);
                let known = if map.main == Some(*start) { self.names.get(begin).map(str::to_owned) } else { None };
                format!("our stub for {what}, patched in at {}+{:#x}", known.unwrap_or_else(|| format!("{name}+{begin:#x}")), site - start - u64::from(begin))
            }
            _ => what.to_owned(),
        };
        map.list.retain(|module| module.end <= start || module.start >= start + len);
        map.add(start, start + len, name, "[our code in the title]", MODULE_OTHER, Code::Ours { site });
    }

    fn unknown(&self, pc: u64) -> Option<i32> {
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        (map.at(pc).is_none() && map.stale()).then_some(map.pid)
    }

    fn known(&self, pc: u64) {
        if self.unknown(pc).is_none() {
            return;
        }
        let _scanning = self.scanning.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pid) = self.unknown(pc) else {
            return;
        };
        let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).unwrap_or_default();
        let unopened = self.map.read().unwrap_or_else(|e| e.into_inner()).unopened(&maps);
        let opened: Vec<_> = unopened.into_iter().map(|path| (open(&path.to_string_lossy()), path)).collect();
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        for (file, path) in opened {
            map.files.insert(path, file);
        }
        map.scan(&maps);
    }

    fn function(tables: &mut Tables, module: u32, start: u64, name: impl FnOnce() -> String) -> u32 {
        if let Some(&id) = tables.interned.functions.get(&(module, start)) {
            return id;
        }
        let id = tables.function_rows.0 + tables.function_rows.1.count;
        tables.function_rows.1.row(&[u64::from(module), start], &[&name()]);
        tables.interned.functions.insert((module, start), id);
        id
    }

    fn resolve(&self, map: &Map, tables: &mut Tables, frame: u32, pc: u64, wait: bool) -> bool {
        let (module, rva, function) = match map.at(pc) {
            None => (0, pc, Self::function(tables, 0, pc & !0xfff, || format!("[unknown {:#x}]", pc & !0xfff))),
            Some(found) => {
                let (id, start, name) = (found.id, found.start, &found.name);
                match &found.code {
                    Code::Elf { bias, file } => {
                        let rva = pc.wrapping_sub(*bias);
                        let symbols = if wait { Some(file.symbols()) } else { file.symbols.get().map(Option::as_ref) };
                        let Some(symbols) = symbols else {
                            return false;
                        };
                        let mut found = symbols.and_then(|symbols| symbols.find(rva));
                        if found.is_none() && symbols.is_some_and(|symbols| symbols.stripped) {
                            let apart = match file.apart.get() {
                                Some(apart) => apart.as_ref(),
                                None if wait => None,
                                None => {
                                    map.fetching.ask(file);
                                    return false;
                                }
                            };
                            found = apart.and_then(|apart| apart.find(rva));
                        }
                        let function = match found {
                            Some((begin, symbol)) => Self::function(tables, id, begin, || symbol),
                            None => Self::function(tables, id, rva, || format!("{name}+{rva:#x}")),
                        };
                        (id, rva, function)
                    }
                    Code::Title(frames) => {
                        let rva = pc - start;
                        let function = match frames.function(pc) {
                            Some((begin, _)) => {
                                let known = if map.main == Some(start) { self.names.get(begin).map(str::to_owned) } else { None };
                                Self::function(tables, id, u64::from(begin), || known.unwrap_or_else(|| format!("{name}+{begin:#x}")))
                            }
                            None => Self::function(tables, id, rva, || format!("{name}+{rva:#x} (leaf)")),
                        };
                        (id, rva, function)
                    }
                    Code::Thunks => (id, pc - start, Self::function(tables, id, 0, || "probe thunk".to_owned())),
                    Code::Ours { .. } => (id, pc - start, Self::function(tables, id, 0, || name.clone())),
                    Code::Kernel(symbols) => {
                        let at = symbols.partition_point(|(address, _)| *address <= pc).saturating_sub(1);
                        let (begin, symbol) = &symbols[at];
                        (id, pc - start, Self::function(tables, id, *begin, || symbol.clone()))
                    }
                    Code::Other => (id, pc - start, Self::function(tables, id, 0, || format!("{name} at {start:#x}"))),
                }
            }
        };
        tables.frame_rows.row(&[u64::from(frame), u64::from(module), rva, u64::from(function)], &[]);
        tables.interned.frame_functions[frame as usize] = function;
        true
    }

    fn frame_in(&self, map: &Map, tables: &mut Tables, pc: u64) -> u32 {
        if let Some(&id) = tables.interned.frames.get(&pc) {
            return id;
        }
        let id = tables.interned.frame_functions.len() as u32;
        tables.interned.frames.insert(pc, id);
        tables.interned.frame_functions.push(u32::MAX);
        tables.interned.decoded.push(false);
        if !self.resolve(map, tables, id, pc, false) {
            tables.interned.waiting.push((id, pc));
        }
        id
    }

    pub fn frame(&self, pc: u64) -> u32 {
        self.known(pc);
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        let mut tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        self.frame_in(&map, &mut tables, pc)
    }

    fn remember(tables: &mut Tables, id: u32, pc: u64) {
        if !std::mem::replace(&mut tables.interned.decoded[id as usize], true) {
            tables.interned.instructions.push((id, pc));
        }
    }

    pub fn instruction(&self, pc: u64) -> u32 {
        self.known(pc);
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        let mut tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let id = self.frame_in(&map, &mut tables, pc);
        Self::remember(&mut tables, id, pc);
        id
    }

    pub fn walk(&self, walker: &mut Walker, mut regs: Registers, stack: &dyn Fn(u64) -> Option<u64>, kernel: &[u64]) -> (u32, u64, u64) {
        let user = regs.rip != 0;
        if user {
            self.known(regs.rip);
        }
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        let walked = &mut walker.walked;
        walked.clear();
        let mut exact = true;
        let mut whole = false;
        let mut reason = 2;
        let sp = regs.gpr[super::unwind::RSP];
        let missing = std::cell::Cell::new(None);
        let stack = &|at| {
            let result = stack(at);
            if result.is_none() { missing.set(Some(at)); }
            result
        };
        while user && walked.len() < DEEPEST {
            let pc = if exact { regs.rip } else { regs.rip.wrapping_sub(1) };
            walked.push(pc);
            let first = walked.len() == 1;
            reason = match map.at(pc).map(|module| &module.code) {
                None => 4,
                Some(Code::Title(_)) => 3,
                _ => 2,
            };
            missing.set(None);
            let stepped = match map.at(pc) {
                None => first && leaf(&mut regs, stack) && map.at(regs.rip.wrapping_sub(1)).is_some(),
                Some(found) => match &found.code {
                    Code::Title(frames) => {
                        regs.rip = pc;
                        frames.step(&mut regs.gpr, &mut regs.rip, stack).is_ok()
                    }
                    Code::Thunks => leaf(&mut regs, stack),
                    Code::Ours { site } if *site != 0 => {
                        regs.rip = site + 1;
                        true
                    }
                    Code::Kernel(_) => false,
                    Code::Other | Code::Ours { .. } => {
                        let before = regs;
                        (first && leaf(&mut regs, stack)) || {
                            regs = before;
                            frame_pointer(&mut regs, stack)
                        }
                    }
                    Code::Elf { bias, file } => match file.cfi() {
                        None => frame_pointer(&mut regs, stack),
                        Some(cfi) => match cfi.step(*bias, &mut regs, exact, stack, &mut walker.ctx) {
                            Ok(Some(signal)) => {
                                exact = signal;
                                if regs.rip == 0 {
                                    whole = true;
                                    break;
                                }
                                continue;
                            }
                            Ok(None) => {
                                whole = true;
                                break;
                            }
                            Err(Fail::Cut) => false,
                            Err(Fail::NoCfi) => frame_pointer(&mut regs, stack),
                        },
                    },
                },
            };
            if !stepped {
                break;
            }
            if regs.rip == 0 {
                whole = true;
                break;
            }
            exact = false;
        }
        let needed = missing.get().and_then(|addr| addr.checked_sub(sp)?.checked_add(8));
        let stop = if !user { 7 } else if whole { 0 } else if walked.len() == DEEPEST { 5 }
            else if needed.is_some() { 1 } else if missing.get().is_some() { 8 } else { reason };
        walked.reverse();
        walked.extend(kernel.iter().rev().enumerate().map(|(at, &pc)| if at + 1 == kernel.len() { pc } else { pc.wrapping_sub(1) }));
        let mut tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let mut node = if whole { schema::NO_STACK as u32 } else { schema::STACK_CUT as u32 };
        let mut last = 0;
        for &pc in walked.iter() {
            last = self.frame_in(&map, &mut tables, pc);
            node = match tables.interned.stacks.get(&(node, last)) {
                Some(&id) => id,
                None => {
                    let id = tables.stack_rows.0 + tables.stack_rows.1.count;
                    tables.stack_rows.1.row(&[u64::from(node), u64::from(last)], &[]);
                    tables.interned.stacks.insert((node, last), id);
                    id
                }
            };
        }
        if let Some(&pc) = walked.last() {
            *tables.interned.self_samples.entry(last).or_default() += 1;
            if kernel.is_empty() { Self::remember(&mut tables, last, pc); }
        }
        (node, stop, if stop == 1 { needed.unwrap_or_default() } else { 0 })
    }

    pub fn flush(&self, last: bool, mut write: impl FnMut(&Rows, u32)) {
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        let modules = std::mem::replace(&mut map.rows, Rows::new(&schema::MODULES));
        let mut tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        if last {
            for &(_, pc) in &tables.interned.waiting {
                if let Some(Code::Elf { bias, file }) = map.at(pc).map(|found| &found.code)
                    && file.symbols().is_some_and(|symbols| symbols.stripped && symbols.find(pc.wrapping_sub(*bias)).is_none())
                {
                    map.fetching.ask(file);
                }
            }
            map.fetching.end();
        }
        for (frame, pc) in std::mem::take(&mut tables.interned.waiting) {
            if !self.resolve(&map, &mut tables, frame, pc, last) {
                tables.interned.waiting.push((frame, pc));
            }
        }
        let placed = if last { self.placed(&map) } else { Rows::new(&schema::NAMES) };
        let frames = std::mem::replace(&mut tables.frame_rows, Rows::new(&schema::FRAMES));
        let Tables { function_rows, stack_rows, .. } = &mut *tables;
        let numbered = [(function_rows, &schema::FUNCTIONS), (stack_rows, &schema::STACKS)].map(|(rows, table)| {
            let first = rows.0;
            rows.0 += rows.1.count;
            (first, std::mem::replace(&mut rows.1, Rows::new(table)))
        });
        let pending = std::mem::take(&mut tables.interned.instructions);
        drop(tables);
        drop(map);
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        let mut code = Vec::with_capacity(pending.len());
        for (frame, pc) in pending {
            let Some(module) = map.at(pc) else { continue; };
            let bytes = match &module.code {
                Code::Title(frames) => frames.instruction(pc),
                Code::Elf { bias, file } => {
                    let address = pc.wrapping_sub(*bias);
                    file.loads.iter().find_map(|&(base, len, start)| {
                        let offset = address.checked_sub(base)?;
                        if offset >= len { return None; }
                        let at = usize::try_from(start.checked_add(offset)?).ok()?;
                        file.data.get(at..at.checked_add(15)?)
                    })
                }
                _ => None,
            };
            if let Some(bytes) = bytes {
                let mut copy = [0u8; 15];
                copy.copy_from_slice(bytes);
                code.push((frame, pc, copy));
            }
        }
        drop(map);
        if !code.is_empty() { write(&super::opcode::decode(&code), 0); }
        write(&modules, 0);
        write(&frames, 0);
        write(&placed, 0);
        for (first, rows) in &numbered {
            write(rows, *first);
        }
    }

    pub fn top(&self) -> Rows {
        let tables = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let mut functions: HashMap<u32, u64> = HashMap::new();
        for (&frame, &samples) in &tables.interned.self_samples {
            *functions.entry(tables.interned.frame_functions[frame as usize]).or_default() += samples;
        }
        let mut all: Vec<(u32, u64)> = functions.into_iter().collect();
        all.sort_unstable_by_key(|&(function, samples)| (std::cmp::Reverse(samples), function));
        let mut rows = Rows::new(&schema::TOP);
        for (function, samples) in all {
            rows.row(&[u64::from(function), samples], &[]);
        }
        rows
    }
}
