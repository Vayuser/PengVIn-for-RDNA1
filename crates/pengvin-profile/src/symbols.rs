use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Acquire, Release};
use std::time::Duration;

use object::{Object, ObjectSection, ObjectSegment, ObjectSymbol, SymbolKind};

pub struct Elf {
    functions: Vec<(u64, u64, Box<str>)>,
    code: Vec<(u64, u64)>,
    pub loads: Vec<(u64, u64, u64)>,
    pub stripped: bool,
    pub build_id: Option<Vec<u8>>,
}

fn functions<'data>(symbols: impl Iterator<Item = object::Symbol<'data, 'data>>, code: &[(u64, u64)]) -> Vec<(u64, u64, Box<str>)> {
    let mut functions: Vec<(u64, u64, Box<str>)> = symbols
        .filter(|symbol| matches!(symbol.kind(), SymbolKind::Text | SymbolKind::Unknown) && symbol.address() != 0)
        .filter(|symbol| symbol.is_definition() && code.iter().any(|&(start, end)| start <= symbol.address() && symbol.address() < end))
        .filter_map(|symbol| Some((symbol.address(), symbol.size(), symbol.name().ok()?)))
        .filter(|(_, _, name)| !name.is_empty() && !name.starts_with('$') && !name.starts_with(".L"))
        .map(|(address, size, name)| (address, size, name.into()))
        .collect();
    functions.sort_unstable_by(|a, b| (a.0, std::cmp::Reverse(a.1), a.2.starts_with("__GI_"), a.2.len(), &a.2).cmp(&(b.0, std::cmp::Reverse(b.1), b.2.starts_with("__GI_"), b.2.len(), &b.2)));
    functions.dedup_by_key(|function| function.0);
    functions
}

impl Elf {
    pub fn load(path: &Path) -> Option<Self> {
        let data = std::fs::read(path).ok()?;
        Self::parse(&data)
    }

    pub fn parse(data: &[u8]) -> Option<Self> {
        let file = object::File::parse(data).ok()?;
        let code: Vec<(u64, u64)> = file
            .sections()
            .filter(|section| section.kind() == object::SectionKind::Text)
            .map(|section| (section.address(), section.address() + section.size()))
            .collect();
        let stripped = file.symbols().next().is_none();
        let functions = functions(file.symbols().chain(file.dynamic_symbols()), &code);
        let loads = file.segments().map(|segment| (segment.address(), segment.size(), segment.file_range().0)).collect();
        let build_id = file.build_id().ok().flatten().map(<[u8]>::to_vec);
        Some(Self { functions, code, loads, stripped, build_id })
    }

    pub fn apart(&self, downloads: &Downloads) -> Option<Self> {
        let id = self.build_id.as_ref().filter(|id| id.len() >= 2)?;
        let hex: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let data = std::fs::read(debug_file(&hex, downloads)?).ok()?;
        let file = object::File::parse(&*data).ok()?;
        if file.build_id().ok().flatten() != Some(id) {
            return None;
        }
        let functions = functions(file.symbols(), &self.code);
        (!functions.is_empty()).then(|| Self { functions, code: self.code.clone(), loads: self.loads.clone(), stripped: false, build_id: self.build_id.clone() })
    }

    pub fn find(&self, address: u64) -> Option<(u64, String)> {
        let at = self.functions.partition_point(|function| function.0 <= address).checked_sub(1)?;
        let (start, size, name) = &self.functions[at];
        let end = match size {
            0 => self.functions.get(at + 1).map_or(u64::MAX, |next| next.0),
            size => start + size,
        };
        (address < end).then(|| (*start, plain(name)))
    }

    pub fn bias(&self, mapped: u64, offset: u64) -> Option<u64> {
        bias(&self.loads, mapped, offset)
    }
}

pub fn loads(data: &[u8]) -> Option<Vec<(u64, u64, u64)>> {
    let file = object::File::parse(data).ok()?;
    Some(file.segments().map(|segment| (segment.address(), segment.size(), segment.file_range().0)).collect())
}

pub fn bias(loads: &[(u64, u64, u64)], mapped: u64, offset: u64) -> Option<u64> {
    loads.iter().find(|&&(_, _, at)| at & !0xfff == offset).map(|&(address, ..)| mapped.wrapping_sub(address & !0xfff))
}

fn plain(name: &str) -> String {
    let nested = name.strip_prefix("_ZN").map(|rest| rest.trim_start_matches(['K', 'V', 'r']));
    let Some(mut rest) = nested.filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit())) else {
        return format!("{:#}", rustc_demangle::demangle(name));
    };
    if rustc_demangle::try_demangle(name).is_ok() {
        return format!("{:#}", rustc_demangle::demangle(name));
    }
    let mut path = Vec::new();
    while let Some(digits) = rest.find(|c: char| !c.is_ascii_digit()).filter(|&digits| digits > 0) {
        let Some(len) = rest[..digits].parse::<usize>().ok().filter(|len| digits + len <= rest.len()) else {
            break;
        };
        path.push(&rest[digits..digits + len]);
        rest = &rest[digits + len..];
    }
    if path.is_empty() { name.to_owned() } else { path.join("::") }
}

pub fn boundary(function: &str) -> String {
    let path = function.strip_prefix("pengvin_gpu::").unwrap_or(function);
    let path = path.strip_prefix("d3d12x::").unwrap_or(path);
    format!("d3d12x.{}", path.replace("::", "."))
}

const MISSED_FOR: Duration = Duration::from_secs(24 * 60 * 60);
const NOT_THERE: &str = "404";
const NO_ANSWER: &str = "000";

#[derive(Default)]
pub struct Downloads {
    running: Mutex<Vec<u32>>,
    closed: AtomicBool,
}

impl Downloads {
    pub fn close(&self) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        self.closed.store(true, Release);
        for &pid in running.iter() {
            // SAFETY: no pointers. `run` takes a pid off this list, under the lock held here,
            // before it reaps the child, so the pid is still that child's.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }

    fn run(&self, command: &mut Command) -> Option<(ExitStatus, String)> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Acquire) {
            return None;
        }
        let mut child = command.spawn().ok()?;
        running.push(child.id());
        drop(running);
        let mut ended = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: `ended` is a writable `siginfo_t`.
        while unsafe { libc::waitid(libc::P_PID, child.id(), ended.as_mut_ptr(), libc::WEXITED | libc::WNOWAIT) } == -1
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {}
        self.running.lock().unwrap_or_else(|e| e.into_inner()).retain(|&pid| pid != child.id());
        let status = child.wait().ok()?;
        let mut said = String::new();
        let _ = child.stdout.take()?.read_to_string(&mut said);
        Some((status, said))
    }
}

fn debug_file(hex: &str, downloads: &Downloads) -> Option<PathBuf> {
    let installed = PathBuf::from(format!("/usr/lib/debug/.build-id/{}/{}.debug", &hex[..2], &hex[2..]));
    if installed.is_file() {
        return Some(installed);
    }
    let cache = std::env::var_os("DEBUGINFOD_CACHE_PATH").map(PathBuf::from).or_else(|| {
        let home = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
        Some(home.join("debuginfod_client"))
    })?;
    let kept = cache.join(hex).join("debuginfo");
    if let Ok(found) = std::fs::metadata(&kept) {
        if found.len() > 0 {
            return Some(kept);
        }
        if found.modified().ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age < MISSED_FOR) {
            return None;
        }
    }
    let servers = std::env::var("DEBUGINFOD_URLS").unwrap_or_default();
    if servers.trim().is_empty() {
        return None;
    }
    std::fs::create_dir_all(kept.parent()?).ok()?;
    let part = kept.with_extension(format!("part-{}", std::process::id()));
    let (mut nowhere, mut answered) = (true, false);
    for server in servers.split_ascii_whitespace() {
        let url = format!("{}/buildid/{hex}/debuginfo", server.trim_end_matches('/'));
        let fetched = downloads.run(
            Command::new("curl")
                .args(["--fail", "--silent", "--location", "--connect-timeout", "5", "--max-time", "60", "--write-out", "%{http_code}", "--output"])
                .arg(&part)
                .arg(&url)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        );
        let Some((fetched, code)) = fetched else {
            let _ = std::fs::remove_file(&part);
            return None;
        };
        if fetched.success() && std::fs::rename(&part, &kept).is_ok() {
            return Some(kept);
        }
        let _ = std::fs::remove_file(&part);
        nowhere &= code == NOT_THERE;
        answered |= code != NO_ANSWER;
    }
    if !answered {
        downloads.close();
    } else if nowhere {
        let _ = std::fs::write(&kept, b"");
    }
    None
}
