use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::um::{ORIGINS, Origin};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const SMALL_GTT_THRESHOLD: u64 = 16 * 1024 * MIB;
const GTT_MIN_FREE_BYTES: u64 = 3072 * MIB;
const GTT_MIN_FREE_SMALL_GTT_BYTES: u64 = 4096 * MIB;
const GTT_HIGH_WATER_BYTES: u64 = 12288 * MIB;
const HEAP_DEVICE_LOCAL: u32 = 1;
/// Physical VRAM headroom kept before pool expansion. Unified with the Vulkan heap
/// budget in `vk::host::reserve_for` (`clamp(budget/16, 256 MiB, 1 GiB)`; the legacy
/// `max(floor, total/8)` sysfs formula stays behind `PENGVIN_CARD_BUDGET_MB=legacy`).
pub(crate) fn vram_reserve_bytes(vram_total: u64) -> u64 {
    crate::vk::host::reserve_for(vram_total)
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BudgetSample {
    pub vram_used: u64,
    pub vram_total: u64,
    pub gtt_used: u64,
    pub gtt_total: u64,
    pub evicted_vram: u64,
}

impl BudgetSample {
    pub(crate) fn vram_low(self) -> bool {
        self.vram_total.saturating_sub(self.vram_used) < vram_reserve_bytes(self.vram_total)
    }

    pub(crate) fn gtt_deficit(self) -> u64 {
        if self.gtt_total == 0 {
            return 0;
        }
        let small = self.gtt_total <= SMALL_GTT_THRESHOLD;
        let reserve = if small { GTT_MIN_FREE_SMALL_GTT_BYTES } else { GTT_MIN_FREE_BYTES };
        let high = if small { self.gtt_total.saturating_sub(reserve) } else { GTT_HIGH_WATER_BYTES };
        reserve.saturating_sub(self.gtt_total.saturating_sub(self.gtt_used))
            .max(self.gtt_used.saturating_sub(high))
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Process {
    pub clients: u64,
    pub vram: u64,
    pub gtt: u64,
    pub cpu: u64,
    /// Card-preferred buffers the kernel holds elsewhere: `amd-evicted-vram`, else `drm-total-vram` minus `drm-resident-vram` (amdgpu on 7.3 prints evicted unsigned, wrapped ~2^54 KiB).
    pub evicted_vram: Option<u64>,
    pub pdev: Option<String>,
}

#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct Device {
    pub vram_used: u64,
    pub vram_total: u64,
    pub gtt_used: u64,
    pub gtt_total: u64,
}

fn kib(value: &str) -> Option<u64> {
    let mut words = value.split_whitespace();
    let n: u64 = words.next()?.parse().ok()?;
    let unit = match words.next().unwrap_or("") {
        "" => 1,
        "KiB" | "kB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        _ => return None,
    };
    n.checked_mul(unit).filter(|&b| i64::try_from(b).is_ok())
}

fn parse_fdinfo(texts: impl IntoIterator<Item = String>, pdev: &str) -> Process {
    let mut seen = std::collections::BTreeSet::new();
    let mut p = Process::default();
    let mut evicted_unknown = false;
    for text in texts {
        let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name).map(str::trim));
        let Some(client) = field("drm-client-id:") else {
            continue;
        };
        if field("drm-memory-vram:").is_none() && field("drm-total-vram:").is_none() {
            continue;
        }
        if !seen.insert(client.to_string()) {
            continue;
        }
        p.clients += 1;
        p.vram += field("drm-memory-vram:").and_then(kib).unwrap_or(0);
        p.gtt += field("drm-memory-gtt:").and_then(kib).unwrap_or(0);
        p.cpu += field("drm-memory-cpu:").and_then(kib).unwrap_or(0);
        let evicted = field("amd-evicted-vram:").and_then(kib).or_else(|| {
            let total = field("drm-total-vram:").and_then(kib)?;
            let resident = field("drm-resident-vram:").and_then(kib)?;
            Some(total.saturating_sub(resident))
        });
        match evicted.and_then(|b| b.checked_add(p.evicted_vram.unwrap_or(0))) {
            Some(total) => p.evicted_vram = Some(total),
            None => evicted_unknown = true,
        }
    }
    if evicted_unknown {
        p.evicted_vram = None;
    }
    p.pdev = (p.clients != 0).then(|| pdev.to_string());
    p
}

fn proc_root() -> Option<PathBuf> {
    let dir = PathBuf::from("/proc/self");
    Some(dir)
}

fn fdinfo() -> Option<PathBuf> {
    Some(proc_root()?.join("fdinfo"))
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Rss {
    pub total: Option<u64>,
    pub anon: Option<u64>,
    pub file: Option<u64>,
    pub shmem: Option<u64>,
}

pub(crate) fn parse_status_rss(text: &str) -> Rss {
    let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name).map(str::trim)).and_then(kib);
    Rss {
        total: field("VmRSS:"),
        anon: field("RssAnon:"),
        file: field("RssFile:"),
        shmem: field("RssShmem:"),
    }
}

pub(crate) fn process_rss() -> Rss {
    let Some(path) = proc_root().map(|d| d.join("status")) else {
        return Rss::default();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Rss::default();
    };
    parse_status_rss(&text)
}

fn read_card_fdinfo(path: &Path, pdev: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("drm-pdev:"))
        .is_some_and(|slot| slot.trim().eq_ignore_ascii_case(pdev))
        .then_some(text)
}

#[derive(Default)]
struct Fds {
    kept: Vec<PathBuf>,
    since_scan: Option<u32>,
}

/// Whether a read scans the whole fdinfo directory: the first, every twelfth after a scan found no file for the card, every 120th.
/// Under Wine a full scan took 287-294 ms against 1.6 ms for the kept files.
fn scan_due(fds: &Fds) -> bool {
    match fds.since_scan {
        None => true,
        Some(reads) => reads >= if fds.kept.is_empty() { 12 } else { 120 },
    }
}

fn read_fdinfo(dir: &Path, fds: &mut Fds, pdev: &str) -> (Vec<String>, bool, usize) {
    fds.since_scan = fds.since_scan.map(|reads| reads.saturating_add(1));
    if !scan_due(fds) {
        let kept: Option<Vec<String>> = fds.kept.iter().map(|f| read_card_fdinfo(f, pdev)).collect();
        if let Some(texts) = kept {
            return (texts, false, fds.kept.len());
        }
    }
    fds.since_scan = Some(0);
    fds.kept.clear();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (Vec::new(), true, 0);
    };
    let mut read = 0;
    let found: Vec<(PathBuf, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            read += 1;
            let path = e.path();
            let text = read_card_fdinfo(&path, pdev)?;
            Some((path, text))
        })
        .collect();
    fds.kept = found.iter().map(|(f, _)| f.clone()).collect();
    (found.into_iter().map(|(_, t)| t).collect(), true, read)
}

static FDS: Mutex<Fds> = Mutex::new(Fds { kept: Vec::new(), since_scan: None });

fn process_kept_fdinfo(dir: &Path, fds: &mut Fds, pdev: Option<&str>) -> Option<Process> {
    let pdev = pdev?;
    if fds.kept.is_empty() {
        return None;
    }
    let kept: Option<Vec<String>> = fds.kept.iter().map(|f| read_card_fdinfo(f, pdev)).collect();
    let texts = kept.unwrap_or_else(|| read_fdinfo(dir, fds, pdev).0);
    let process = parse_fdinfo(texts, pdev);
    (process.clients != 0).then_some(process)
}

fn opened_pdev() -> Option<&'static str> {
    crate::d3d12x::backend::initialized()?.ctx.host().pci_pdev.as_deref()
}

fn process_fdinfo(dir: &Path, fds: &mut Fds, pdev: Option<&str>) -> (Process, bool, usize) {
    let Some(pdev) = pdev else {
        return (Process::default(), false, 0);
    };
    let (texts, scanned, read) = read_fdinfo(dir, fds, pdev);
    (parse_fdinfo(texts, pdev), scanned, read)
}

pub(crate) fn process_timed() -> (Process, bool, usize) {
    let Some(dir) = fdinfo() else {
        return (Process::default(), false, 0);
    };
    let mut fds = FDS.lock().unwrap_or_else(|e| e.into_inner());
    process_fdinfo(&dir, &mut fds, opened_pdev())
}

pub(crate) fn process_kept() -> Option<Process> {
    let dir = fdinfo()?;
    let mut fds = FDS.lock().unwrap_or_else(|e| e.into_inner());
    process_kept_fdinfo(&dir, &mut fds, opened_pdev())
}

fn evicted_vram_fast() -> Option<u64> {
    process_kept()?.evicted_vram
}

static CACHED_PDEV: OnceLock<String> = OnceLock::new();
static CACHED_BUDGET: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

struct BudgetRefreshState {
    last_refresh: Option<Instant>,
    last_discover: Option<Instant>,
}

static BUDGET_REFRESH: Mutex<BudgetRefreshState> = Mutex::new(BudgetRefreshState {
    last_refresh: None,
    last_discover: None,
});

fn publish_budget_sample(card: Device, evicted_vram: u64, pdev: Option<&str>) {
    if let Some(slot) = pdev {
        let _ = CACHED_PDEV.set(slot.to_string());
    }
    CACHED_BUDGET[0].store(card.vram_used, Ordering::Relaxed);
    CACHED_BUDGET[1].store(card.vram_total, Ordering::Relaxed);
    CACHED_BUDGET[2].store(card.gtt_used, Ordering::Relaxed);
    CACHED_BUDGET[3].store(card.gtt_total, Ordering::Relaxed);
    CACHED_BUDGET[4].store(evicted_vram, Ordering::Relaxed);
}

pub(crate) fn cached_budget_sample() -> BudgetSample {
    BudgetSample {
        vram_used: CACHED_BUDGET[0].load(Ordering::Relaxed),
        vram_total: CACHED_BUDGET[1].load(Ordering::Relaxed),
        gtt_used: CACHED_BUDGET[2].load(Ordering::Relaxed),
        gtt_total: CACHED_BUDGET[3].load(Ordering::Relaxed),
        evicted_vram: CACHED_BUDGET[4].load(Ordering::Relaxed),
    }
}

pub(crate) fn refresh_budget_sample(min_interval: Duration) -> BudgetSample {
    const DISCOVER_RETRY: Duration = Duration::from_secs(5);
    let now = Instant::now();
    let should_discover = {
        let mut st = BUDGET_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
        if st.last_refresh.is_some_and(|t| now.duration_since(t) < min_interval) {
            return cached_budget_sample();
        }
        st.last_refresh = Some(now);
        if CACHED_PDEV.get().is_none()
            && st.last_discover.is_none_or(|t| now.duration_since(t) >= DISCOVER_RETRY)
        {
            st.last_discover = Some(now);
            true
        } else {
            false
        }
    };

    if should_discover {
        let (kernel, _, _) = process_timed();
        if let Some(pdev) = kernel.pdev.as_deref() {
            if let Some(card) = device(pdev) {
                publish_budget_sample(card, kernel.evicted_vram.unwrap_or(0), Some(pdev));
            } else {
                let _ = CACHED_PDEV.set(pdev.to_string());
            }
        }
        return cached_budget_sample();
    }

    if let Some(pdev) = CACHED_PDEV.get()
        && let Some(card) = device(pdev)
    {
        let evicted = evicted_vram_fast().unwrap_or_else(|| CACHED_BUDGET[4].load(Ordering::Relaxed));
        publish_budget_sample(card, evicted, None);
    }
    cached_budget_sample()
}

pub(crate) fn card_dir(pdev: &str) -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::fs::read_dir("/sys/class/drm").ok()?;
        dir.filter_map(Result::ok)
            .map(|e| e.path().join("device"))
            .find(|d| {
                std::fs::read_to_string(d.join("uevent"))
                    .is_ok_and(|u| u.lines().any(|l| l.strip_prefix("PCI_SLOT_NAME=") == Some(pdev)))
                    && d.join("mem_info_gtt_total").exists()
            })
    })
    .as_deref()
}

pub(crate) fn device(pdev: &str) -> Option<Device> {
    let dir = card_dir(pdev)?;
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok()?.trim().parse::<u64>().ok();
    Some(Device {
        vram_used: read("mem_info_vram_used")?,
        vram_total: read("mem_info_vram_total")?,
        gtt_used: read("mem_info_gtt_used")?,
        gtt_total: read("mem_info_gtt_total")?,
    })
}

/// How close the kernel's RAM side for the card may come to its cap before it is said: command
/// submissions fail when an evicted buffer cannot be validated back into it.
pub(crate) fn margin(total: u64) -> u64 {
    (total / 16).max(1 << 30)
}

pub(crate) fn mb(bytes: u64) -> u64 {
    bytes / MIB
}

pub(crate) struct Aside<T> {
    send: std::sync::mpsc::SyncSender<T>,
}

impl<T: Send + 'static> Aside<T> {
    pub(crate) fn new(name: &str, mut work: impl FnMut(T) + Send + 'static) -> Option<Self> {
        let (send, take) = std::sync::mpsc::sync_channel::<T>(1);
        pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, name, 0, move || take.iter().for_each(&mut work))
            .ok()?;
        Some(Self { send })
    }

    pub(crate) fn give(&self, piece: T) -> Given<T> {
        use std::sync::mpsc::TrySendError;
        match self.send.try_send(piece) {
            Ok(()) => Given::Taken,
            Err(TrySendError::Full(_)) => Given::Busy,
            Err(TrySendError::Disconnected(piece)) => Given::Gone(piece),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Given<T> {
    Taken,
    Busy,
    Gone(T),
}

static XMEM_TELLER: OnceLock<fn(&str)> = OnceLock::new();

pub(crate) fn set_xmem_teller(tell: fn(&str)) {
    let _ = XMEM_TELLER.set(tell);
}

const TELL_EVERY: Duration = Duration::from_secs(5);
const PERIODIC: &str = "every 5 s";

struct Clock {
    stop: std::sync::mpsc::Sender<()>,
}

impl Clock {
    fn start(every: Duration, mut sample: impl FnMut(&str) + Send + 'static) -> std::io::Result<Self> {
        let (stop, stopped) = std::sync::mpsc::channel();
        #[cfg(test)]
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "card memory", 0, move || {
            #[cfg(test)]
            let _guard = tracing::dispatcher::set_default(&dispatch);
            while stopped.recv_timeout(every) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sample(PERIODIC))).is_err() {
                    tracing::warn!("card memory: periodic sample panicked; stopping periodic samples");
                    break;
                }
            }
        })?;
        Ok(Self { stop })
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

pub(crate) fn start() -> std::io::Result<impl Drop> {
    Clock::start(TELL_EVERY, sample)
}

fn sample(when: &str) {
    // memory snapshots release their locks before querying the physical device.
    // the accounts take no compile permits, pipeline cache locks or submission locks.
    if cfg!(feature = "diagnostics") || pengvin_probe::ON {
        tell(when);
    } else {
        let (_, _, _, card, _) = kernel_now();
        told_apart(when, card);
    }
    crate::d3d12x::textures::liveness::tell(when);
    crate::vk::feed::tell(when);
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct DriverMemory {
    card: u64,
    ram: u64,
    card_other: u64,
    ram_other: u64,
    ram_own: u64,
}

fn driver_memory(
    host_card: u64,
    host_ram: u64,
    pools_card: u64,
    pools_ram: u64,
    pools_ram_paged_in_driver_heap: u64,
    blocks_card: u64,
    blocks_host: u64,
) -> DriverMemory {
    let card = host_card.saturating_sub(pools_card);
    let ram = host_ram.saturating_sub(pools_ram);
    let card_other = card.saturating_sub(blocks_card);
    let ram_other = ram.saturating_sub(blocks_host);
    let ram_own = ram_other.saturating_sub(pools_ram_paged_in_driver_heap);
    DriverMemory { card, ram, card_other, ram_other, ram_own }
}

pub(crate) fn heap_usage() -> Option<(u64, u64)> {
    let vk = crate::d3d12x::backend::initialized()?;
    let props = &vk.ctx.memory_properties;
    let (mut host_card, mut host_ram) = (0, 0);
    for heap in 0..props.memoryHeapCount {
        let (_, used) = vk.ctx.heap_budget(heap)?;
        if props.memoryHeaps[heap as usize].flags & HEAP_DEVICE_LOCAL != 0 {
            host_card += used;
        } else {
            host_ram += used;
        }
    }
    Some((host_card, host_ram))
}

/// This process's VRAM use relative to the driver's budget for the device-local heaps
/// (`VK_EXT_memory_budget`). It is a "near the limit" gate, not the card-wide resident figure the
/// kernel counter gives on amdgpu. `None` when the extension or the live backend is absent.
pub fn device_memory_percent() -> Option<f64> {
    let vk = crate::d3d12x::backend::initialized()?;
    let props = &vk.ctx.memory_properties;
    let (budgets, usages) = vk.ctx.heap_budgets()?;
    let (mut budget, mut used) = (0u64, 0u64);
    for heap in 0..props.memoryHeapCount {
        if props.memoryHeaps[heap as usize].flags & HEAP_DEVICE_LOCAL == 0 {
            continue;
        }
        let heap = heap as usize;
        budget = budget.checked_add(*budgets.get(heap)?)?;
        used = used.checked_add(*usages.get(heap)?)?;
    }
    (budget > 0).then_some(100.0 * used as f64 / budget as f64)
}

/// The PCI vendor ID of the selected physical device, for host probes that need it without a
/// vendor-specific sysfs tree (a proprietary NVIDIA driver publishes no `drm-pdev` fdinfo).
pub fn device_vendor_id() -> Option<u32> {
    Some(crate::d3d12x::backend::initialized()?.ctx.vendor_id)
}

/// The PCI slot of the selected physical device, in the kernel's `0000:03:00.0` form. Host probes
/// can compare it with a card's `drm-pdev` and skip a stale card: a hybrid host may keep the
/// display iGPU in fdinfo while the title runs on a discrete GPU whose `/dev/nvidia*` nodes carry
/// no `drm-pdev` at all.
pub fn device_pci_pdev() -> Option<String> {
    opened_pdev().map(str::to_owned)
}

#[derive(Clone, Default)]
pub(crate) struct Cpu {
    pub process_percent: f32,
    pub threads: Vec<CpuThread>,
    pub window_ns: u64,
}

/// One of the busiest threads: what names it, its role and its share of one CPU over the window.
#[derive(Clone, Default)]
pub(crate) struct CpuThread {
    pub tid: u32,
    /// The title's own description, or the host's name; empty when only the role and tid say which.
    pub name: String,
    pub class: &'static str,
    pub percent: f32,
}

/// The title's description, else the host's registration; a title thread it named nothing stays empty.
fn thread_name(
    description: Option<String>,
    class: Option<pengvin_linux::thread::Class>,
    registered: Option<&str>,
    comm: &str,
) -> String {
    if let Some(description) = description {
        return description;
    }
    if matches!(class, Some(pengvin_linux::thread::Class::Title { .. })) {
        return String::new();
    }
    registered.filter(|name| !name.is_empty()).unwrap_or(comm).to_owned()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CpuTicks {
    used: u64,
    started: u64,
}

fn cpu_ticks(stat: &str) -> Option<(&str, CpuTicks)> {
    let (_, named) = stat.split_once('(')?;
    let (name, tail) = named.rsplit_once(')')?;
    let mut fields = tail.split_ascii_whitespace();
    let user = fields.nth(11)?.parse::<u64>().ok()?;
    let system = fields.next()?.parse::<u64>().ok()?;
    let started = fields.nth(6)?.parse().ok()?;
    Some((name, CpuTicks { used: user.checked_add(system)?, started }))
}

struct CpuSample {
    at: Instant,
    process: CpuTicks,
    threads: HashMap<u32, CpuTicks>,
}

#[derive(Default)]
pub(crate) struct CpuSampler {
    samples: VecDeque<CpuSample>,
}

impl CpuSampler {
    pub(crate) fn read(&mut self) -> Option<Cpu> {
        static HZ: OnceLock<i64> = OnceLock::new();
        let hz = *HZ.get_or_init(|| unsafe { libc::sysconf(libc::_SC_CLK_TCK) });
        if hz <= 0 {
            return None;
        }
        let at = Instant::now();
        let process_stat = std::fs::read("/proc/self/stat").ok()?;
        let (_, process) = cpu_ticks(&String::from_utf8_lossy(&process_stat))?;
        let mut threads = HashMap::new();
        let mut names = HashMap::new();
        for entry in std::fs::read_dir("/proc/self/task").ok()?.flatten() {
            let Some(tid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(stat) = std::fs::read(entry.path().join("stat")) else {
                continue;
            };
            let text = String::from_utf8_lossy(&stat);
            let Some((name, ticks)) = cpu_ticks(&text) else {
                continue;
            };
            threads.insert(tid, ticks);
            names.insert(tid, name.to_owned());
        }

        const WINDOW: Duration = Duration::from_secs(1);
        while self.samples.get(1).is_some_and(|sample| at.duration_since(sample.at) >= WINDOW) {
            self.samples.pop_front();
        }
        self.samples.push_back(CpuSample { at, process, threads });
        let oldest = self.samples.front()?;
        let latest = self.samples.back()?;
        let elapsed = at.duration_since(oldest.at);
        if elapsed < WINDOW {
            return None;
        }
        let percent = |before: CpuTicks, after: CpuTicks| {
            (before.started == after.started)
                .then(|| after.used.checked_sub(before.used))
                .flatten()
                .map(|ticks| (100.0 * ticks as f64 / hz as f64 / elapsed.as_secs_f64()) as f32)
        };
        let process_percent = percent(oldest.process, process)?;
        let mut hot: Vec<_> = latest.threads.iter().filter_map(|(&tid, &ticks)| {
            let used = percent(*oldest.threads.get(&tid)?, ticks)?;
            (used > 0.0).then_some((tid, used))
        }).collect();
        hot.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let threads = hot.into_iter().take(3).map(|(tid, used)| {
            let info = pengvin_linux::thread::info(tid);
            let class = info.as_ref().map(|info| info.class);
            let name = thread_name(
                pengvin_win32::thread::description_for_tid(tid),
                class,
                info.as_ref().map(|info| info.name()),
                &names.remove(&tid).unwrap_or_default(),
            );
            CpuThread { tid, name, class: class.map_or("-", |class| class.name()), percent: used }
        }).collect();
        Some(Cpu { process_percent, threads, window_ns: elapsed.as_nanos() as u64 })
    }
}

fn kernel_now() -> (Process, bool, usize, Device, f64) {
    let read_start = std::time::Instant::now();
    let (kernel, fds_rescanned, fds_read) = process_timed();
    let card = kernel.pdev.as_deref().and_then(device).unwrap_or_default();
    if card.vram_total > 0 {
        publish_budget_sample(card, kernel.evicted_vram.unwrap_or(0), kernel.pdev.as_deref());
    }
    (kernel, fds_rescanned, fds_read, card, read_start.elapsed().as_secs_f64() * 1000.0)
}

fn told_apart(when: &str, card: Device) {
    crate::vk::memory::tell(when);
    if let Some(line) = crate::um::virtual_alloc_changed() {
        tracing::info!("{line}");
    }
    if let Some(tell) = XMEM_TELLER.get() {
        tell(when);
    }
    near_cap(card);
}

pub(crate) fn tell(when: &str) {
    let (kernel, fds_rescanned, fds_read, card, kernel_read_ms) = kernel_now();
    let rss = process_rss();
    let accounts = crate::um::accounts();
    let of = |o: Origin| accounts[ORIGINS.iter().position(|&x| x == o).unwrap_or(0)];
    let (title, pages, resources, images, ours) =
        (of(Origin::TitleCommitted), of(Origin::TitlePages), of(Origin::TitleResources), of(Origin::Images), of(Origin::Ours));
    let blocks = crate::vk::memory::usage_peek();
    let (pools, buffers, freed) = crate::d3d12x::backend::command_buffers();
    let let_go = accounts.iter().map(|a| a.let_go).sum::<u64>();
    let pools_card = accounts.iter().map(|a| a.vulkan_card).sum::<u64>();
    let pools_ram = accounts.iter().map(|a| a.vulkan_ram).sum::<u64>();
    let pools_ram_paged_in_driver_heap =
        accounts.iter().map(|a| a.ram_paged_in_driver_heap).sum::<u64>();
    // -1 in the line: the driver's usage is unknown (see `heap_usage`).
    let heap = heap_usage();
    let driver = heap.map(|(host_card, host_ram)| {
        driver_memory(
            host_card,
            host_ram,
            pools_card,
            pools_ram,
            pools_ram_paged_in_driver_heap,
            blocks.card_bytes,
            blocks.host_bytes,
        )
    });
    let driver_mb = |field: fn(&DriverMemory) -> u64| driver.as_ref().map_or(-1, |d| mb(field(d)) as i64);
    if pengvin_probe::attached() {
        use pengvin_probe::facts::{Owner, Place};
        let held = [
            (Owner::Kernel, kernel.vram, kernel.gtt),
            (Owner::TitleCommitted, title.card, title.ram),
            (Owner::TitlePages, pages.card, pages.ram),
            (Owner::TitleResources, resources.card, resources.ram),
            (Owner::Images, images.card, images.ram),
            (Owner::Ours, ours.card, ours.ram),
            (Owner::Driver, driver.as_ref().map_or(0, |d| d.card_other), driver.as_ref().map_or(0, |d| d.ram_own)),
            (Owner::ImageAllocations, blocks.card_used, blocks.host_used),
            (Owner::ImageReserve, blocks.card_bytes.saturating_sub(blocks.card_used), blocks.host_bytes.saturating_sub(blocks.host_used)),
        ];
        for (owner, card, ram) in held {
            pengvin_probe::emit!(Held { place: Place::Vram, owner, bytes: card });
            pengvin_probe::emit!(Held { place: Place::Gtt, owner, bytes: ram });
        }
    }
    let unowned = crate::d3d12x::textures::unowned();
    let by_level = crate::vk::image::paged_counts();
    let hidden = crate::d3d12x::textures::hidden_under_images();
    tracing::info!(
        when,
        kernel_card_mb = mb(kernel.vram),
        kernel_ram_mb = mb(kernel.gtt),
        kernel_unplaced_mb = mb(kernel.cpu),
        kernel_evicted_card_mb = kernel.evicted_vram.map_or(-1, |b| mb(b) as i64),
        process_rss_mb = rss.total.map_or(-1, |b| mb(b) as i64),
        process_anon_mb = rss.anon.map_or(-1, |b| mb(b) as i64),
        process_file_mb = rss.file.map_or(-1, |b| mb(b) as i64),
        process_shmem_mb = rss.shmem.map_or(-1, |b| mb(b) as i64),
        drm_clients = kernel.clients,
        kernel_read_ms,
        fds_rescanned,
        fds_read,
        card_used_mb = mb(card.vram_used),
        card_total_mb = mb(card.vram_total),
        ram_side_used_mb = mb(card.gtt_used),
        ram_side_cap_mb = mb(card.gtt_total),
        title_committed_card_mb = mb(title.card),
        title_committed_ram_mb = mb(title.ram),
        title_pages_card_mb = mb(pages.card),
        title_pages_ram_mb = mb(pages.ram),
        title_resources_card_mb = mb(resources.card),
        title_resources_ram_mb = mb(resources.ram),
        image_blocks_card_mb = mb(images.card),
        image_blocks_ram_mb = mb(images.ram),
        image_blocks_given_back_mb = mb(images.given),
        images_in_blocks_mb = mb(blocks.title_used),
        image_pages_mb = mb(blocks.pages_bytes),
        images_in_pages_mb = mb(blocks.pages_used),
        image_page_addresses_mb = mb(blocks.space_used),
        images_held_whole_for_writes = crate::d3d12x::textures::made_whole(),
        image_layouts_unknown = by_level[1],
        images_with_pages_hidden_under_them = hidden[0],
        images_asked_to_let_levels_go = hidden[1],
        image_page_mappings_failed = by_level[4],
        image_pages_kept_after_failed_mappings_mb = mb(by_level[5]),
        image_pools_zeroed_when_new_mb = mb(crate::vk::memory::grown_zeroed()),
        images_unowned = unowned.images,
        images_unowned_mb = mb(unowned.bytes),
        images_over_unmapped_title_memory = unowned.unmapped,
        images_over_unmapped_title_memory_mb = mb(unowned.unmapped_bytes),
        ours_card_mb = mb(ours.card),
        ours_ram_mb = mb(ours.ram),
        let_go_mapped_mb = mb(let_go),
        driver_card_mb = driver_mb(|d| d.card),
        driver_ram_mb = driver_mb(|d| d.ram),
        driver_card_image_blocks_mb = mb(blocks.card_bytes),
        driver_card_image_blocks_used_mb = mb(blocks.card_used),
        driver_card_other_mb = driver_mb(|d| d.card_other),
        driver_ram_image_blocks_mb = mb(blocks.host_bytes),
        driver_ram_image_blocks_used_mb = mb(blocks.host_used),
        driver_ram_other_mb = driver_mb(|d| d.ram_other),
        driver_ram_own_mb = driver_mb(|d| d.ram_own),
        command_pools = pools,
        command_buffers = buffers,
        command_buffers_freed = freed,
        outside_reaches = crate::um::outside_reaches(),
        "card memory: the kernel's numbers for this process and the card, then ours by kind (card as we placed it)"
    );
    if pengvin_probe::ON {
        let zero = crate::vk::image::zero_counts();
        let small = crate::vk::image::small_image_sums();
        tracing::info!(
            when,
            images_held_by_level = by_level[0],
            image_levels_let_go = by_level[2],
            image_levels_without_memory = by_level[3],
            image_levels_shown_mb = mb(zero[0]),
            image_levels_zeroed_when_shown_mb = mb(zero[1]),
            image_levels_zeroed_when_let_go_mb = mb(zero[2]),
            small_images_whole = small.whole[0],
            small_images_whole_layout_kib = small.whole[1] >> 10,
            small_images_whole_driver_kib = small.whole[2] >> 10,
            small_images_whole_taken_kib = small.whole[3] >> 10,
            small_images_whole_in_4k_steps_kib = small.whole[4] >> 10,
            small_images_whole_layout_fell_back_to_driver = small.whole[5],
            small_images_paged = small.paged[0],
            small_images_paged_layout_kib = small.paged[1] >> 10,
            small_images_paged_driver_kib = small.paged[2] >> 10,
            small_images_paged_reserved_kib = small.paged[3] >> 10,
            small_images_paged_in_4k_steps_kib = small.paged[4] >> 10,
            small_images_paged_layout_fell_back_to_driver = small.paged[5],
            small_images_paged_held_kib = small.paged_held >> 10,
            twin_images_taken_kib = small.twins_taken >> 10,
            "card memory: image levels and small images, as the profiling build counts them"
        );
    }
    crate::footprint::tell(when, heap.map(|(card, _)| card));
    told_apart(when, card);
}

fn near_cap(card: Device) {
    static NEAR: AtomicBool = AtomicBool::new(false);
    if card.gtt_total == 0 {
        return;
    }
    let left = card.gtt_total.saturating_sub(card.gtt_used);
    let near = left < margin(card.gtt_total);
    if near != NEAR.swap(near, Ordering::Relaxed) && near {
        tracing::warn!(
            left_mb = mb(left),
            used_mb = mb(card.gtt_used),
            cap_mb = mb(card.gtt_total),
            "card memory: the kernel's RAM side for the card is near its cap; at the cap command submissions fail (\"Not enough memory for command submission\")"
        );
    }
}

#[cfg(test)]
mod cpu_tests {
    use super::*;

    #[test]
    fn proc_stat_counts_only_user_and_system_ticks_after_the_last_parenthesis() {
        let stat = "82 (present (clock) worker) R 1 2 3 4 5 6 7 8 9 10 101 19 800 700 16 17 18 19 975 21";
        assert_eq!(
            cpu_ticks(stat),
            Some(("present (clock) worker", CpuTicks { used: 120, started: 975 }))
        );
        assert_eq!(cpu_ticks("82 (incomplete) R 1"), None);
    }

    #[test]
    fn a_title_thread_the_title_named_shows_that_name_instead_of_its_placeholder() {
        use pengvin_linux::thread::Class;
        let title = Some(Class::Title { priority: 0 });
        assert_eq!(thread_name(None, title, Some("title thread"), "title thread"), "");
        assert_eq!(
            thread_name(Some("frame submit".into()), title, Some("title thread"), "title thread"),
            "frame submit"
        );
    }

    #[test]
    fn a_host_thread_keeps_its_registration_name_and_an_unregistered_one_its_comm() {
        use pengvin_linux::thread::Class;
        let present = Some(Class::Present);
        assert_eq!(thread_name(None, present, Some("present (clock)"), "comm"), "present (clock)");
        assert_eq!(thread_name(None, None, None, "amdgpu_cs"), "amdgpu_cs");
    }

    #[test]
    fn vm_rss_is_the_sum_of_the_resident_parts_the_hud_reports() {
        let status = "VmRSS:\t  2048 kB\nRssAnon:\t 1024 kB\nRssFile:\t 768 kB\nRssShmem:\t 256 kB\n";
        let rss = parse_status_rss(status);
        assert_eq!(rss.total, Some(2 << 20));
        let parts = rss.anon.unwrap() + rss.file.unwrap() + rss.shmem.unwrap();
        assert_eq!(rss.total, Some(parts));
    }
}
