use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::CStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use pengvin_probe::{Mutex, MutexGuard};

use pengvin_linux::mem::Store;

use super::arena::{Arena, Card, PoolPage, Stopped};
use super::feed::{self, Feed, View};
use super::ffi::*;
use super::host::TitleMemory;

const PAGE: u64 = 4096;

pub enum Provider {
    Driver(Driver),
    Arena(ArenaMemory),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardWaits {
    Ready(Vec<(VkSemaphore, u64)>),
    /// The feed's staging ring is full: drop any lane submit lock, wait for `(semaphore, value)`
    /// on the card, then re-acquire and retry.
    Wait(VkSemaphore, u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PagesFrom {
    pub fd: RawFd,
    /// The pages are buffers of the card driver's: one maps only from its first byte.
    pub card: bool,
}

impl Provider {
    /// # Safety
    ///
    /// `request.ppData` is null or points to a pointer the driver may write its answer to.
    pub(crate) unsafe fn request(&self, memory: VkDeviceMemory, request: &VkUmTagRADV) -> VkResult {
        match self {
            Self::Driver(driver) => unsafe { driver.request(memory, request) },
            Self::Arena(memory) => answer(memory.arena.span(), request),
        }
    }

    /// The driver orders its own page-table changes and never calls `stopped`.
    pub(crate) fn bind(
        &self,
        entries: &[VkUnifiedMemoryBindPENGVIN],
        effect: u32,
        stopped: Stopped<'_>,
    ) -> Result<(), (usize, VkResult)> {
        match self {
            Self::Driver(driver) => driver.bind(entries, effect),
            Self::Arena(memory) => bind(&memory.arena, &memory.ram, entries, stopped),
        }
    }

    pub(crate) fn make_pages(
        &self,
        grain: u64,
        bytes: u64,
        card: bool,
        pool: &mut u64,
    ) -> VkResult {
        match self {
            Self::Driver(driver) => unsafe {
                (driver.pages.make)(driver.device, grain, bytes, VkBool32::from(card), pool)
            },
            Self::Arena(memory) => memory.ram().make(grain, bytes, pool),
        }
    }

    pub(crate) fn pages(
        &self,
        pool: u64,
        first: u32,
        pages: &mut [VkUnifiedMemoryPagePENGVIN],
    ) -> VkResult {
        match self {
            Self::Driver(driver) => unsafe {
                (driver.pages.get)(
                    driver.device,
                    pool,
                    first,
                    pages.len() as u32,
                    pages.as_mut_ptr(),
                )
            },
            Self::Arena(memory) => memory.ram().pages(pool, first, pages),
        }
    }

    pub(crate) fn free_pages(&self, pool: u64, bound: &mut u32) -> VkResult {
        match self {
            Self::Driver(driver) => unsafe { (driver.pages.free)(driver.device, pool, bound) },
            Self::Arena(memory) => memory.ram().free(pool, bound),
        }
    }

    pub(crate) fn stored(&self, pool: u64, store: Store) {
        if let Self::Arena(memory) = self {
            memory.ram().stored(pool, store);
        }
    }

    pub fn card_waits(&self, lanes: feed::Lanes<'_>) -> Result<CardWaits, VkResult> {
        match self {
            Self::Driver(_) => Ok(CardWaits::Ready(Vec::new())),
            Self::Arena(memory) => memory.card_waits(lanes),
        }
    }

    /// What `card_waits` would hand a submission without flushing the feed: the last bind and the last copy.
    pub fn standing_waits(&self) -> Vec<(VkSemaphore, u64)> {
        match self {
            Self::Driver(_) => Vec::new(),
            Self::Arena(memory) => memory.standing_waits(),
        }
    }

    pub(crate) fn pages_from(&self, pool: u64) -> Option<PagesFrom> {
        match self {
            Self::Driver(driver) => Some(PagesFrom {
                fd: driver.pages.drm_fd,
                card: true,
            }),
            Self::Arena(memory) => memory.ram().pools.get(&pool).map(|pool| PagesFrom {
                fd: pool.fd.as_raw_fd(),
                card: false,
            }),
        }
    }

    pub(crate) fn memory_fd(&self, memory: VkDeviceMemory, fd: &mut RawFd) -> VkResult {
        match self {
            Self::Driver(driver) => driver.memory_fd(memory, fd),
            Self::Arena(_) => VK_ERROR_FEATURE_NOT_PRESENT,
        }
    }

    pub fn title_memory(&self) -> TitleMemory {
        match self {
            Self::Driver(_) => TitleMemory::Identity,
            Self::Arena(memory) if memory.arena.identity() => TitleMemory::Identity,
            Self::Arena(memory) => TitleMemory::Rebased {
                base: memory.arena.base(),
                size: memory.arena.span(),
            },
        }
    }

    pub fn arena(&self) -> Option<&Arena> {
        match self {
            Self::Driver(_) => None,
            Self::Arena(memory) => Some(&memory.arena),
        }
    }

    pub fn claim(&self, at: u64, end: u64) {
        if let Self::Arena(memory) = self {
            memory.feed.claim(at, end);
            memory.arena.invalidate_feed();
        }
    }

    pub fn card_wrote(&self, at: u64, bytes: &[u8]) -> Result<u64, VkResult> {
        match self {
            Self::Driver(_) => Ok(0),
            Self::Arena(memory) => memory.card_wrote(at, bytes),
        }
    }

    pub fn announce(&self, at: u64, end: u64) {
        if let Self::Arena(memory) = self {
            memory.feed.announce(at, end);
            memory.arena.invalidate_feed();
        }
    }

    pub fn feed_snapshot(&self) -> Option<super::feed::FeedSnapshot> {
        match self {
            Self::Driver(_) => None,
            Self::Arena(memory) => Some(memory.feed.snapshot()),
        }
    }
}

pub type Lacks = (&'static CStr, &'static str);

const PATCHED_RADV: &str = "the patched RADV (see 'Patched Mesa' in README.md)";

pub struct Driver {
    device: VkDevice,
    set_tag: PFN_vkSetDebugUtilsObjectTagEXT,
    bind: PFN_vkBindUnifiedMemoryPENGVIN,
    pages: UnifiedMemoryPages,
    memory_fd: PFN_vkGetMemoryFdKHR,
}

impl Driver {
    pub fn new(
        device: VkDevice,
        set_tag: Option<PFN_vkSetDebugUtilsObjectTagEXT>,
        bind: Option<PFN_vkBindUnifiedMemoryPENGVIN>,
        pages: Option<UnifiedMemoryPages>,
        memory_fd: Option<PFN_vkGetMemoryFdKHR>,
    ) -> Result<Self, Lacks> {
        Ok(Self {
            device,
            set_tag: set_tag.ok_or((c"vkSetDebugUtilsObjectTagEXT", "VK_EXT_debug_utils"))?,
            bind: bind.ok_or((c"vkBindUnifiedMemoryPENGVIN", PATCHED_RADV))?,
            pages: pages.ok_or((c"vkMakeUnifiedMemoryPagesPENGVIN", PATCHED_RADV))?,
            memory_fd: memory_fd.ok_or((c"vkGetMemoryFdKHR", "VK_KHR_external_memory_fd"))?,
        })
    }

    unsafe fn request(&self, memory: VkDeviceMemory, request: &VkUmTagRADV) -> VkResult {
        let info = VkDebugUtilsObjectTagInfoEXT {
            sType: VK_STRUCTURE_TYPE_DEBUG_UTILS_OBJECT_TAG_INFO_EXT,
            pNext: std::ptr::null(),
            objectType: VK_OBJECT_TYPE_DEVICE_MEMORY,
            objectHandle: memory,
            tagName: VK_UM_TAG_RADV,
            tagSize: size_of::<VkUmTagRADV>(),
            pTag: std::ptr::from_ref(request).cast(),
        };
        unsafe { (self.set_tag)(self.device, &info) }
    }

    fn bind(
        &self,
        entries: &[VkUnifiedMemoryBindPENGVIN],
        effect: u32,
    ) -> Result<(), (usize, VkResult)> {
        let mut failed = 0u32;
        let result = unsafe {
            (self.bind)(
                self.device,
                entries.len() as u32,
                entries.as_ptr(),
                effect,
                &mut failed,
            )
        };
        if result == VK_SUCCESS {
            Ok(())
        } else {
            Err((failed as usize, result))
        }
    }

    fn memory_fd(&self, memory: VkDeviceMemory, fd: &mut RawFd) -> VkResult {
        let info = VkMemoryGetFdInfoKHR {
            sType: VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
            pNext: std::ptr::null(),
            memory,
            handleType: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
        };
        unsafe { (self.memory_fd)(self.device, &info, fd) }
    }
}

#[derive(Clone)]
struct Pool {
    fd: Arc<OwnedFd>,
    start: u64,
    bytes: u64,
    grain: u64,
}

#[derive(Clone)]
struct Ranges<T>(BTreeMap<u64, (u64, T)>);

impl<T> Default for Ranges<T> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<T: Copy + Eq> Ranges<T> {
    fn over(&self, start: u64, end: u64) -> Vec<(u64, u64, T)> {
        let mut parts: Vec<(u64, u64, T)> = self
            .0
            .range(..end)
            .rev()
            .take_while(|&(_, &(to, _))| to > start)
            .map(|(&from, &(to, shows))| (from.max(start), to.min(end), shows))
            .collect();
        parts.reverse();
        parts
    }

    fn remove(&mut self, start: u64, end: u64) {
        let over: Vec<u64> = self
            .0
            .range(..end)
            .rev()
            .take_while(|&(_, &(to, _))| to > start)
            .map(|(&from, _)| from)
            .collect();
        for from in over {
            let Some((to, shows)) = self.0.remove(&from) else {
                continue;
            };
            if from < start {
                self.0.insert(from, (start, shows));
            }
            if to > end {
                self.0.insert(end, (to, shows));
            }
        }
    }

    fn insert(&mut self, start: u64, end: u64, shows: T) {
        self.remove(start, end);
        self.0.insert(start, (end, shows));
    }

    fn insert_coalesced(&mut self, mut start: u64, mut end: u64, shows: T) {
        self.remove(start, end);
        if let Some((&prev_from, &(prev_to, prev_shows))) = self.0.range(..start).next_back()
            && prev_to == start
            && prev_shows == shows
        {
            self.0.remove(&prev_from);
            start = prev_from;
        }
        if let Some(&(next_to, next_shows)) = self.0.get(&end)
            && next_shows == shows
        {
            self.0.remove(&end);
            end = next_to;
        }
        self.0.insert(start, (end, shows));
    }

    fn at(&self, addr: u64) -> Option<(u64, u64, T)> {
        let (&from, &(to, shows)) = self.0.range(..=addr).next_back()?;
        (to > addr).then_some((from, to, shows))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Source {
    pool: u64,
    delta: u64,
}

#[derive(Default)]
struct Ram {
    pools: HashMap<u64, Pool>,
    made: u64,
    /// The file stays open while any of this arena's pools can be mapped.
    backing: Option<Arc<OwnedFd>>,
    end: u64,
    shown: Arc<Mutex<Shown>>,
}

/// Lock order: taken after the title's side, with no other of ours held, so a submission reads it while a bind waits on the arena and lanes.
#[derive(Default)]
struct Shown {
    cpu_generation: u64,
    card_generation: u64,
    card: Ranges<Source>,
    /// The card memory each bound address is in, and that memory's offset less the address.
    pieces: Ranges<(VkDeviceMemory, u64)>,
    /// Bytes of the pieces bound after the bind that published `card` and `pieces`.
    piece_bytes: u64,
    stores: HashMap<Store, u64>,
    window: Option<PoolWindow>,
    pools: HashMap<u64, Pool>,
}

// Pool offsets only grow, even after free. Beyond this prefix reads fall back to pread.
const POOL_WINDOW: usize = 1 << 40;

struct PoolWindow {
    base: usize,
    reserved: usize,
    mapped: u64,
    backed: Vec<Cell<u64>>,
}

impl PoolWindow {
    fn reserve() -> Option<Self> {
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                POOL_WINDOW,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return None;
        }
        if (base as usize) < pengvin_linux::mem::SPACE.end {
            unsafe { libc::munmap(base, POOL_WINDOW) };
            return None;
        }
        Some(Self {
            base: base as usize,
            reserved: POOL_WINDOW,
            mapped: 0,
            backed: Vec::new(),
        })
    }

    fn extend(&mut self, pool: &Pool) {
        let end = pool.start + pool.bytes;
        if pool.start != self.mapped || end > POOL_WINDOW as u64 {
            return;
        }
        let target = (self.base + pool.start as usize) as *mut _;
        // SAFETY: make has grown the file through end. Only replace the next page-aligned
        // part of our reservation, never a range already published to readers.
        let result = unsafe {
            libc::mmap(
                target,
                pool.bytes as usize,
                libc::PROT_READ,
                libc::MAP_SHARED | libc::MAP_FIXED,
                pool.fd.as_raw_fd(),
                pool.start as libc::off_t,
            )
        };
        if result == target {
            self.mapped = end;
            self.backed.resize_with((end / PAGE).div_ceil(64) as usize, Default::default);
            return;
        }
        pool_file_error("mmap", VK_ERROR_MEMORY_MAP_FAILED);
        // MAP_FIXED may have removed the reservation before failing. Never replace
        // a mapping another thread acquired in that gap.
        let restored = unsafe {
            libc::mmap(
                target,
                pool.bytes as usize,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE
                    | libc::MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        if restored != target {
            // The kernel may have kept the old reservation. Release only the known tail
            // and keep Drop away from the uncertain range.
            if end < POOL_WINDOW as u64 {
                unsafe { libc::munmap((self.base + end as usize) as *mut _, POOL_WINDOW - end as usize) };
            }
            self.reserved = pool.start as usize;
        }
    }

    fn forget(&self, pool: &Pool) {
        let mut page = pool.start / PAGE;
        let end = (pool.start + pool.bytes).min(self.mapped) / PAGE;
        while page < end {
            let bits = &self.backed[(page / 64) as usize];
            let count = (64 - page % 64).min(end - page);
            let mask = (u64::MAX >> (64 - count)) << (page % 64);
            bits.set(bits.get() & !mask);
            page += count;
        }
    }

    // Only free can punch holes. Cache positive probes until then.
    fn backed(&self, start: u64) -> bool {
        let page = start / PAGE;
        let bits = &self.backed[(page / 64) as usize];
        let bit = 1 << (page % 64);
        if bits.get() & bit == 0 {
            let at = (self.base + start as usize) as *mut _;
            let mut resident = 0;
            // SAFETY: this is one aligned page in the mapped prefix, so mincore writes one byte.
            if unsafe { libc::mincore(at, PAGE as usize, &mut resident) } != 0 || resident & 1 == 0 {
                return false;
            }
            bits.set(bits.get() | bit);
        }
        true
    }
}

// Shown can outlive Ram through ArenaMemory's second Arc. Keep the mapping until its last reader.
impl Drop for PoolWindow {
    fn drop(&mut self) {
        if self.reserved != 0 {
            unsafe { libc::munmap(self.base as *mut _, self.reserved) };
        }
    }
}

fn view((at, end, source): (u64, u64, Source)) -> View {
    View {
        at,
        end,
        pool: source.pool,
        delta: source.delta,
    }
}

impl Shown {
    fn update_card(&mut self, updates: &[(u64, u64, Option<Source>)]) {
        for &(at, end, source) in updates {
            match source {
                Some(source) => self.card.insert(at, end, source),
                None => self.card.remove(at, end),
            }
            self.card_generation += 1;
        }
    }
}

impl feed::Title for Shown {
    fn cpu_generation(&self) -> Option<(u64, u64)> {
        Some((self.cpu_generation, pengvin_linux::mem::Table::store_generation()))
    }

    fn card_generation(&self) -> Option<u64> {
        Some(self.card_generation)
    }

    /// Every row of the table's that maps a pool's pages, whatever its access: a page the CPU
    /// wrote before it lost its write access is listed all the same.
    fn cpu(&self) -> Vec<View> {
        let rows = pengvin_linux::mem::rows().into_iter();
        rows.filter_map(|row| {
            let pengvin_linux::mem::Source::Store { store, offset } = row.source else {
                return None;
            };
            let &pool = self.stores.get(&store)?;
            let at = row.range.start as u64;
            Some(View {
                at,
                end: row.range.end as u64,
                pool,
                delta: offset.wrapping_sub(at),
            })
        })
        .collect()
    }

    fn card(&self, at: u64, end: u64) -> Vec<View> {
        let mut out: Vec<View> = Vec::new();
        for entry in self.card.over(at, end) {
            let next = view(entry);
            match out.last_mut() {
                Some(last)
                    if last.end == next.at && last.pool == next.pool && last.delta == next.delta =>
                {
                    last.end = next.end;
                }
                _ => out.push(next),
            }
        }
        out
    }

    fn read(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
        let Some(pool) = self.pools.get(&pool) else {
            return Ok(false);
        };
        let offset = pool.file_range(offset, out.len())?;
        read_full(out, offset, |out, offset| {
            let offset = libc::off_t::try_from(offset)
                .ok()
                .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EOVERFLOW))?;
            let got = unsafe {
                libc::pread(
                    pool.fd.as_raw_fd(),
                    out.as_mut_ptr().cast(),
                    out.len(),
                    offset,
                )
            };
            if got < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(got as usize)
            }
        })
        .map(|()| true)
    }

    fn read_changed(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
        use std::sync::atomic::{AtomicU64, Ordering};

        let Some(made) = self.pools.get(&pool) else {
            return Ok(false);
        };
        let start = made.file_range(offset, out.len())?;
        let Some(window) = &self.window else {
            return self.read(pool, offset, out);
        };
        if out.len() != PAGE as usize
            || !aligned(start)
            || start >= window.mapped
            || !window.backed(start)
        {
            return self.read(pool, offset, out);
        }
        let src = (window.base + start as usize) as *const AtomicU64;
        for (i, dst) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            // SAFETY: The held closure locks Shown for the read. Free punches holes under
            // that same lock, and the mapped prefix never shrinks. Each aligned x86-64
            // load samples both 4-byte words once while the title writes via another VMA.
            let word = unsafe { (*src.add(i)).load(Ordering::Relaxed) };
            dst.copy_from_slice(&word.to_ne_bytes());
        }
        Ok(true)
    }

    fn write_pool(&self, pool: u64, offset: u64, bytes: &[u8]) -> Result<bool, VkResult> {
        let Some(pool) = self.pools.get(&pool) else {
            return Ok(false);
        };
        let (mut bytes, mut offset) = (bytes, pool.file_range(offset, bytes.len())?);
        while !bytes.is_empty() {
            let at = libc::off_t::try_from(offset).ok().ok_or(VK_ERROR_MEMORY_MAP_FAILED)?;
            let put = unsafe {
                libc::pwrite(pool.fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), at)
            };
            match put {
                0 => return Err(VK_ERROR_MEMORY_MAP_FAILED),
                put if put > 0 => {
                    offset += put as u64;
                    bytes = &bytes[put as usize..];
                }
                _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
                _ => return Err(VK_ERROR_MEMORY_MAP_FAILED),
            }
        }
        Ok(true)
    }

    fn sparse_run(&self, pool: u64, offset: u64, end: u64) -> Option<(bool, u64)> {
        let pool = self.pools.get(&pool)?;
        if offset >= end || end > pool.bytes {
            return Some((false, end));
        }
        let Ok(file_start) = libc::off_t::try_from(pool.start + offset) else {
            return Some((false, end));
        };
        // SAFETY: `pool.fd` is an open memfd owned by `self.pools`; every other reader/writer on
        // this fd uses positional `pread`/`pwrite` or `mmap`, so moving the fd's file offset with
        // `lseek(SEEK_DATA/SEEK_HOLE)` while holding the `Shown` lock cannot race with them.
        let found = unsafe { libc::lseek(pool.fd.as_raw_fd(), file_start, libc::SEEK_DATA) };
        if found < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) {
                return Some((true, end));
            }
            return Some((false, end));
        }
        let found = found as u64;
        if found >= pool.start + end {
            return Some((true, end));
        }
        let data_at = (found.saturating_sub(pool.start) & !(PAGE - 1)).clamp(offset, end);
        if data_at > offset {
            return Some((true, data_at));
        }
        // SAFETY: same as above (`pool.fd` is valid and all other accesses are positional/`mmap`).
        let hole = unsafe { libc::lseek(pool.fd.as_raw_fd(), file_start, libc::SEEK_HOLE) };
        if hole < 0 {
            return Some((false, end));
        }
        let hole = hole as u64;
        if hole >= pool.start + end {
            return Some((false, end));
        }
        let min_end = offset.saturating_add(PAGE).min(end);
        let hole_at = (hole.saturating_sub(pool.start) & !(PAGE - 1)).clamp(min_end, end);
        Some((false, hole_at))
    }

    fn piece_of(&self, page: u64) -> Option<(u64, u64)> {
        let (_, _, (memory, delta)) = self.pieces.at(page)?;
        Some((memory, page.wrapping_add(delta)))
    }

    fn piece_run(&self, page: u64) -> Option<(u64, u64, u64)> {
        let (_, to, (memory, delta)) = self.pieces.at(page)?;
        Some((to, memory, delta))
    }

    fn piece_bytes(&self) -> u64 {
        self.piece_bytes
    }
}

fn read_full(
    mut out: &mut [u8],
    mut offset: u64,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
) -> Result<(), VkResult> {
    while !out.is_empty() {
        match read(out, offset) {
            Ok(0) => return Err(VK_ERROR_MEMORY_MAP_FAILED),
            Ok(got) => {
                offset += got as u64;
                out = &mut out[got..];
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(VK_ERROR_MEMORY_MAP_FAILED),
        }
    }
    Ok(())
}

impl Pool {
    /// Feed offsets are relative to the pool even though CPU mappings use file offsets.
    fn file_range(&self, offset: u64, len: usize) -> Result<u64, VkResult> {
        if offset
            .checked_add(len as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(VK_ERROR_MEMORY_MAP_FAILED);
        }
        Ok(self.start + offset)
    }
}

impl Ram {
    fn told(&self) -> MutexGuard<'_, Shown> {
        self.shown.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn make(&mut self, grain: u64, bytes: u64, pool: &mut u64) -> VkResult {
        if !grain.is_power_of_two() || grain < PAGE || bytes == 0 || !aligned(bytes) {
            return VK_ERROR_MEMORY_MAP_FAILED;
        }
        let Some(end) = self
            .end
            .checked_add(bytes)
            .and_then(|end| libc::off_t::try_from(end).ok())
        else {
            return VK_ERROR_OUT_OF_HOST_MEMORY;
        };
        if self.backing.is_none() {
            let fd = unsafe { libc::memfd_create(c"pengvin-pools".as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                return pool_file_error("memfd_create", VK_ERROR_OUT_OF_HOST_MEMORY);
            }
            self.backing = Some(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }));
        }
        let fd = self.backing.as_ref().unwrap();
        if unsafe { libc::ftruncate(fd.as_raw_fd(), end) } != 0 {
            return pool_file_error("ftruncate", VK_ERROR_OUT_OF_HOST_MEMORY);
        }
        let made = Pool {
            fd: fd.clone(),
            start: self.end,
            bytes,
            grain,
        };
        self.end = end as u64;
        self.made += 1;
        let mut told = self.told();
        if made.start == 0 {
            told.window = PoolWindow::reserve();
        }
        if let Some(window) = &mut told.window {
            window.extend(&made);
        }
        told.pools.insert(self.made, made.clone());
        drop(told);
        self.pools.insert(self.made, made);
        *pool = self.made;
        VK_SUCCESS
    }

    /// A closed store's number may be reused: the last pool told of it is the one it stores.
    fn stored(&self, pool: u64, store: Store) {
        if self.pools.contains_key(&pool) {
            let mut told = self.told();
            if told.stores.insert(store, pool) != Some(pool) {
                told.cpu_generation += 1;
            }
        }
    }

    fn shown(&self, pool: u64, grain: u64) -> Vec<(u64, u64)> {
        let told = self.told();
        told.card
            .0
            .iter()
            .filter(|(_, (_, source))| source.pool == pool)
            .map(|(&from, &(to, source))| {
                let offset = from.wrapping_add(source.delta);
                (offset / grain, (offset + (to - from) - 1) / grain)
            })
            .collect()
    }

    fn pages(&self, pool: u64, first: u32, pages: &mut [VkUnifiedMemoryPagePENGVIN]) -> VkResult {
        let Some(made) = self.pools.get(&pool) else {
            return VK_ERROR_MEMORY_MAP_FAILED;
        };
        let (first, end) = (u64::from(first), u64::from(first) + pages.len() as u64);
        if end > made.bytes.div_ceil(made.grain) {
            return VK_ERROR_MEMORY_MAP_FAILED;
        }
        for (index, page) in (first..).zip(pages.iter_mut()) {
            let offset = index * made.grain;
            *page = VkUnifiedMemoryPagePENGVIN {
                mapOffset: made.start + offset,
                size: made.grain.min(made.bytes - offset),
                present: 1,
                bound: 0,
            };
        }
        for (low, high) in self.shown(pool, made.grain) {
            for index in low.max(first)..(high + 1).min(end) {
                pages[(index - first) as usize].bound += 1;
            }
        }
        VK_SUCCESS
    }

    fn free(&mut self, pool: u64, bound: &mut u32) -> VkResult {
        let Some(made) = self.pools.get(&pool) else {
            return VK_ERROR_MEMORY_MAP_FAILED;
        };
        if let Some(page) = self
            .shown(pool, made.grain)
            .into_iter()
            .map(|(low, _)| low)
            .min()
        {
            *bound = page as u32;
            return VK_ERROR_MEMORY_MAP_FAILED;
        }
        let mut told = self.told();
        // The table has closed this pool's CPU mappings, and the card shows none of it.
        // Drop only its pages; neighbours in the same file must keep their bytes.
        let discard = unsafe {
            libc::fallocate(
                made.fd.as_raw_fd(),
                libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                made.start as libc::off_t,
                made.bytes as libc::off_t,
            )
        };
        if discard != 0 {
            return pool_file_error("fallocate(PUNCH_HOLE)", VK_ERROR_MEMORY_MAP_FAILED);
        }
        if let Some(window) = &told.window {
            window.forget(made);
        }
        told.pools.remove(&pool);
        let stores = told.stores.len();
        told.stores.retain(|_, named| *named != pool);
        if told.stores.len() != stores {
            told.cpu_generation += 1;
        }
        drop(told);
        self.pools.remove(&pool);
        VK_SUCCESS
    }
}

fn pool_file_error(call: &str, result: VkResult) -> VkResult {
    use std::sync::atomic::{AtomicU64, Ordering};
    static FAILURES: AtomicU64 = AtomicU64::new(0);
    let error = std::io::Error::last_os_error();
    let failures = FAILURES.fetch_add(1, Ordering::Relaxed) + 1;
    if failures.is_power_of_two() {
        tracing::warn!(call, %error, errno = error.raw_os_error(), failures, "arena pool backing failed");
    }
    result
}

/// The title's memory on a host whose driver does not map it.
pub struct ArenaMemory<
    C: Card = super::arena::VkCard,
    U: feed::Copies = feed::VkCopies,
    W: feed::Watch = feed::Dirty,
> {
    arena: Arena<C>,
    ram: Mutex<Ram>,
    shown: Arc<Mutex<Shown>>,
    feed: Feed<U, W>,
}

impl<C: Card, U: feed::Copies, W: feed::Watch> ArenaMemory<C, U, W> {
    pub fn new(mut arena: Arena<C>, feed: Feed<U, W>) -> Self {
        let ram = Ram::default();
        arena.copies = Some(feed.point());
        Self {
            arena,
            shown: ram.shown.clone(),
            ram: Mutex::new(ram),
            feed,
        }
    }

    fn ram(&self) -> MutexGuard<'_, Ram> {
        self.ram.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn card_wrote(&self, at: u64, bytes: &[u8]) -> Result<u64, VkResult> {
        let held = |then: &mut dyn FnMut(&dyn feed::Title)| {
            then(&*self.shown.lock().unwrap_or_else(|e| e.into_inner()))
        };
        let result = self.feed.card_wrote(at, bytes, &held);
        self.arena.invalidate_feed();
        result
    }

    fn card_waits(&self, lanes: feed::Lanes<'_>) -> Result<CardWaits, VkResult> {
        // The changes are read before the bind, so the copies wait for the binds that made them.
        let bind = std::cell::Cell::new(None);
        let changes = || {
            let changes = self.arena.changes();
            let wait = self.arena.wait();
            bind.set(wait);
            (changes, wait)
        };
        let held = |then: &mut dyn FnMut(&dyn feed::Title)| {
            then(&*self.shown.lock().unwrap_or_else(|e| e.into_inner()))
        };
        match self.feed.flush(&changes, lanes, &held)? {
            feed::Flushed::Ready(fed) => Ok(CardWaits::Ready(
                bind.get().into_iter().chain(fed).collect(),
            )),
            feed::Flushed::Wait(sem, val) => Ok(CardWaits::Wait(sem, val)),
        }
    }

    fn standing_waits(&self) -> Vec<(VkSemaphore, u64)> {
        self.arena.wait().into_iter().chain(self.feed.wait()).collect()
    }
}

impl ArenaMemory {
    /// Copies go first: they name the arena's buffer.
    ///
    /// # Safety
    ///
    /// As [`Arena::destroy`].
    pub unsafe fn destroy(&self) {
        unsafe { self.feed.destroy() };
        unsafe { self.arena.destroy() };
    }
}

const fn aligned(value: u64) -> bool {
    value & (PAGE - 1) == 0
}

fn inside(at: u64, len: u64, span: u64) -> bool {
    let end = at.checked_add(len);
    len != 0 && aligned(at | len) && end.is_some_and(|end| end <= span)
}

/// Only the title's space declaration is the arena's to answer: it spans everything, so the space need only be inside it.
fn answer(span: u64, request: &VkUmTagRADV) -> VkResult {
    let space = VK_MEMORY_ALIAS_SPACE_BIT_RADV | VK_MEMORY_ALIAS_IDENTITY_BIT_RADV;
    let flags = request.protection;
    if request.unmap != 0 || flags & VK_MEMORY_ALIAS_SPACE_BIT_RADV == 0 || flags & !space != 0 {
        return VK_ERROR_FEATURE_NOT_PRESENT;
    }
    if inside(request.pAddress as u64, request.size, span) {
        VK_SUCCESS
    } else {
        VK_ERROR_MEMORY_MAP_FAILED
    }
}

fn sources(
    ram: &Ram,
    span: u64,
    entries: &[VkUnifiedMemoryBindPENGVIN],
) -> Result<Vec<Option<Source>>, (usize, VkResult)> {
    let source = |entry: &VkUnifiedMemoryBindPENGVIN| {
        if !inside(entry.address, entry.size, span) {
            return Err(VK_ERROR_MEMORY_MAP_FAILED);
        }
        if entry.pool == 0 {
            return Ok(None);
        }
        if entry.flags & VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN != 0 {
            return Err(VK_ERROR_FEATURE_NOT_PRESENT);
        }
        let end = entry.offset.checked_add(entry.size);
        let pool = ram.pools.get(&entry.pool);
        if !aligned(entry.offset) || !pool.zip(end).is_some_and(|(pool, end)| end <= pool.bytes) {
            return Err(VK_ERROR_MEMORY_MAP_FAILED);
        }
        Ok(Some(Source {
            pool: entry.pool,
            delta: entry.offset.wrapping_sub(entry.address),
        }))
    };
    let each = entries.iter().enumerate();
    each.map(|(index, entry)| source(entry).map_err(|result| (index, result)))
        .collect()
}

fn whole_pool_page(card: &Ranges<Source>, page_start: u64, page_size: u64) -> Option<PoolPage> {
    let page_end = page_start.checked_add(page_size)?;
    let parts = card.over(page_start, page_end);
    let &(first_from, mut covered_to, source) = parts.first()?;
    if first_from != page_start {
        return None;
    }
    for &(from, to, next) in &parts[1..] {
        if from != covered_to || next != source {
            return None;
        }
        covered_to = to;
    }
    if covered_to != page_end {
        return None;
    }
    let offset = page_start.wrapping_add(source.delta);
    if !offset.is_multiple_of(page_size) {
        return None;
    }
    Some(PoolPage {
        pool: source.pool,
        offset,
    })
}

/// The arena is told of every entry while the title's side is locked, so binds reach it in pool order; the lock is released before it binds.
fn bind<C: Card>(
    arena: &Arena<C>,
    ram: &Mutex<Ram>,
    entries: &[VkUnifiedMemoryBindPENGVIN],
    stopped: Stopped<'_>,
) -> Result<(), (usize, VkResult)> {
    let mut first = None;
    let mut give = Vec::new();
    let mut pools = HashMap::new();
    let arena_page = arena.page();
    let mut extra_changes = Vec::new();
    let mut card_updates = Vec::new();
    let shown;
    let batch_undo;
    {
        let ram = ram.lock().unwrap_or_else(|e| e.into_inner());
        shown = ram.shown.clone();
        let sources = sources(&ram, arena.span(), entries)?;
        let mut ops = Vec::new();
        // `Shown` is read under `ram` without mutating `Shown.card` yet: a concurrent feed flush
        // while `flush_with_commit` waits to stop the lanes must still see the old source, never
        // bytes from a replacement pool whose bind has not been accepted.
        let mut staged_card = ram.told().card.clone();
        for (index, (entry, source)) in entries.iter().zip(sources).enumerate() {
            let (at, len) = (entry.address, entry.size);
            let prev = staged_card.over(at, at + len);
            let Some(source) = source else {
                staged_card.remove(at, at + len);
                card_updates.push((at, at + len, None));
                ops.push(super::arena::BatchOp::Unmap(at, len));
                extra_changes.push(feed::Change::Taken(at, len));
                continue;
            };
            for &(from, to, was) in &prev {
                if was != source {
                    ops.push(super::arena::BatchOp::Replaced(from, to - from));
                    extra_changes.push(feed::Change::Fresh(from, to - from));
                }
            }
            staged_card.insert(at, at + len, source);
            card_updates.push((at, at + len, Some(source)));
            ops.push(super::arena::BatchOp::Map(at, len));
            first.get_or_insert(index);
            give.push((at, len));
        }
        for &(at, len) in &give {
            let first_page = at / arena_page;
            let end_page = at
                .saturating_add(len)
                .min(arena.span())
                .div_ceil(arena_page);
            for page in first_page..end_page {
                if let Some(pool_page) =
                    whole_pool_page(&staged_card, page * arena_page, arena_page)
                {
                    pools.insert(page, pool_page);
                }
            }
        }
        batch_undo = arena.apply_batch(&ops);
        if first.is_none() {
            shown.lock().unwrap_or_else(|e| e.into_inner()).update_card(&card_updates);
            for change in extra_changes {
                arena.invalidate(change);
            }
            return Ok(());
        }
    }
    let Some(first) = first else {
        return Ok(());
    };
    match arena.flush_with_commit(&give, &pools, &extra_changes, stopped, |binds, pieces| {
        let mut told = shown.lock().unwrap_or_else(|e| e.into_inner());
        told.piece_bytes = pieces;
        told.update_card(&card_updates);
        for bind in binds {
            told.card_generation += 1;
            match bind.piece {
                Some(piece) => told.pieces.insert_coalesced(
                    bind.at,
                    bind.at + bind.size,
                    (piece.memory, piece.offset.wrapping_sub(bind.at)),
                ),
                None => told.pieces.remove(bind.at, bind.at + bind.size),
            }
        }
    }) {
        Ok(_) => Ok(()),
        Err(refused) => {
            arena.rollback_batch(batch_undo);
            Err((first, refused))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::arena::tests::{
        CLOCK, LANES, PAGE as CARD_PAGE, SMALL, Stub, arena, arena_on, lanes,
    };
    use super::super::arena::{Bind, CHUNK, IDLE, SPAN};
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const TAKE: u32 = 0x0020_0000;
    const GIVE: u32 = 0x0040_0000;
    const PLACE: u32 = 0x0080_0000;
    const PAGED: u32 = VK_MEMORY_ALIAS_POOL_BIT_RADV;
    const ON_CARD: u32 = VK_MEMORY_ALIAS_CARD_BIT_RADV;
    const SPACE: u32 = VK_MEMORY_ALIAS_SPACE_BIT_RADV | VK_MEMORY_ALIAS_IDENTITY_BIT_RADV;
    const NOW: u32 = VK_UNIFIED_MEMORY_EFFECT_NOW_PENGVIN;
    const GRAIN: u64 = 2 << 20;
    const TITLE: u64 = 0x12_3456_0000;
    const FAILED: VkResult = VK_ERROR_MEMORY_MAP_FAILED;

    #[derive(Debug, Clone, PartialEq)]
    enum Called {
        Tag(VkDevice, [u64; 5], usize, [u64; 5]),
        Bind(VkDevice, Vec<VkUnifiedMemoryBindPENGVIN>, u32),
        Make(VkDevice, u64, u64, u32),
        Get(VkDevice, u64, u32, u32),
        Free(VkDevice, u64),
        Fd(VkDevice, [u64; 4]),
    }

    thread_local! {
        static CALLED: RefCell<Vec<Called>> = const { RefCell::new(Vec::new()) };
        static ANSWER: Cell<(VkResult, u32)> = const { Cell::new((VK_SUCCESS, 0)) };
    }

    fn called() -> Vec<Called> {
        CALLED.with_borrow_mut(std::mem::take)
    }

    fn answered(call: Called) -> (VkResult, u32) {
        CALLED.with_borrow_mut(|calls| calls.push(call));
        ANSWER.get()
    }

    unsafe extern "system" fn door_tag(
        device: VkDevice,
        info: *const VkDebugUtilsObjectTagInfoEXT,
    ) -> VkResult {
        let info = unsafe { &*info };
        let tag = unsafe { &*info.pTag.cast::<VkUmTagRADV>() };
        unsafe { tag.ppData.write(tag.pAddress) };
        let head = [
            u64::from(info.sType),
            info.pNext as u64,
            u64::from(info.objectType),
            info.objectHandle,
            info.tagName,
        ];
        let body = [
            tag.offset,
            tag.size,
            tag.pAddress as u64,
            tag.aliasSize,
            u64::from(tag.protection) << 32 | u64::from(tag.unmap),
        ];
        answered(Called::Tag(device, head, info.tagSize, body)).0
    }

    unsafe extern "system" fn door_bind(
        device: VkDevice,
        count: u32,
        entries: *const VkUnifiedMemoryBindPENGVIN,
        effect: u32,
        failed: *mut u32,
    ) -> VkResult {
        let entries = unsafe { std::slice::from_raw_parts(entries, count as usize) };
        let (result, index) = answered(Called::Bind(device, entries.to_vec(), effect));
        unsafe { failed.write(index) };
        result
    }

    const DRIVER_POOL: u64 = 0x7f00_dead_0000;

    unsafe extern "system" fn door_make(
        device: VkDevice,
        grain: u64,
        size: u64,
        card: VkBool32,
        pool: *mut u64,
    ) -> VkResult {
        unsafe { pool.write(DRIVER_POOL) };
        answered(Called::Make(device, grain, size, card)).0
    }

    fn driver_page(index: u32) -> VkUnifiedMemoryPagePENGVIN {
        VkUnifiedMemoryPagePENGVIN {
            mapOffset: 0x1_0000_3000 + u64::from(index) * 0x5000,
            size: GRAIN,
            present: index % 2,
            bound: index,
        }
    }

    unsafe extern "system" fn door_get(
        device: VkDevice,
        pool: u64,
        first: u32,
        count: u32,
        pages: *mut VkUnifiedMemoryPagePENGVIN,
    ) -> VkResult {
        for index in 0..count {
            unsafe { pages.add(index as usize).write(driver_page(first + index)) };
        }
        answered(Called::Get(device, pool, first, count)).0
    }

    unsafe extern "system" fn door_free(device: VkDevice, pool: u64, bound: *mut u32) -> VkResult {
        let (result, page) = answered(Called::Free(device, pool));
        unsafe { bound.write(page) };
        result
    }

    unsafe extern "system" fn door_fd(
        device: VkDevice,
        info: *const VkMemoryGetFdInfoKHR,
        fd: *mut i32,
    ) -> VkResult {
        let info = unsafe { &*info };
        let seen = [
            u64::from(info.sType),
            info.pNext as u64,
            info.memory,
            u64::from(info.handleType),
        ];
        let (result, number) = answered(Called::Fd(device, seen));
        unsafe { fd.write(number as i32) };
        result
    }

    const DEVICE: VkDevice = 0xdead;
    const DRM: RawFd = 41;

    fn driver_pages() -> UnifiedMemoryPages {
        UnifiedMemoryPages {
            drm_fd: DRM,
            make: door_make,
            get: door_get,
            free: door_free,
        }
    }

    fn driver(answer: (VkResult, u32)) -> Provider {
        ANSWER.set(answer);
        called();
        let driver = Driver::new(
            DEVICE,
            Some(door_tag),
            Some(door_bind),
            Some(driver_pages()),
            Some(door_fd),
        );
        Provider::Driver(driver.expect("every entry point"))
    }

    fn tag(
        (offset, size, address, alias_size): (u64, u64, u64, u64),
        protection: u32,
        unmap: bool,
        out: *mut *mut c_void,
    ) -> VkUmTagRADV {
        VkUmTagRADV {
            offset,
            size,
            pAddress: address as *mut c_void,
            aliasSize: alias_size,
            protection,
            unmap: u32::from(unmap),
            ppData: out,
        }
    }

    fn pool(ram: &mut Ram, grain: u64, bytes: u64) -> u64 {
        let mut pool = 0;
        assert_eq!(ram.make(grain, bytes, &mut pool), VK_SUCCESS);
        pool
    }

    fn described(
        ram: &Ram,
        pool: u64,
        first: u32,
        count: usize,
    ) -> Result<Vec<VkUnifiedMemoryPagePENGVIN>, VkResult> {
        let mut pages = vec![VkUnifiedMemoryPagePENGVIN::default(); count];
        match ram.pages(pool, first, &mut pages) {
            VK_SUCCESS => Ok(pages),
            refused => Err(refused),
        }
    }

    fn pages(at: u64, len: u64, pool: u64, offset: u64) -> VkUnifiedMemoryBindPENGVIN {
        VkUnifiedMemoryBindPENGVIN {
            address: at,
            size: len,
            pool,
            offset,
            flags: 0,
            _pad: 0,
        }
    }

    fn nothing(at: u64, len: u64) -> VkUnifiedMemoryBindPENGVIN {
        pages(at, len, 0, 0)
    }

    #[test]
    fn the_driver_is_sent_the_request_as_um_built_it() {
        let provider = driver((FAILED, 0));
        let mut out: *mut c_void = std::ptr::null_mut();
        let request = tag((0x1000, 0x2000, TITLE, 0x7000), 3, false, &mut out);
        let result = unsafe { provider.request(0xfeed, &request) };
        assert_eq!(result, FAILED);
        assert_eq!(out as u64, TITLE);
        let head = [1_000_128_001, 0, 8, 0xfeed, 0x7261_6476_756d_0001];
        let body = [0x1000, 0x2000, TITLE, 0x7000, 3 << 32];
        assert_eq!(called(), [Called::Tag(DEVICE, head, 48, body)]);
        assert_eq!(provider.title_memory(), TitleMemory::Identity);
        assert!(provider.arena().is_none());
    }

    #[test]
    fn the_driver_is_sent_the_bind_as_um_built_it() {
        let provider = driver((VK_SUCCESS, 0));
        let batch = [
            pages(TITLE, 2 * PAGE, 0x7000_0000_0000, GRAIN),
            nothing(TITLE + GRAIN, PAGE),
            VkUnifiedMemoryBindPENGVIN {
                flags: VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN
                    | VK_UNIFIED_MEMORY_BIND_NO_SHADOW_BIT_PENGVIN,
                ..pages(TITLE + 2 * GRAIN, PAGE, 0xfeed, 0)
            },
        ];
        let stopped = |_: &mut dyn FnMut(&[(VkSemaphore, u64)])| -> Result<(), VkResult> {
            panic!("the driver orders its own")
        };
        let next_submit = VK_UNIFIED_MEMORY_EFFECT_NEXT_SUBMIT_PENGVIN;
        assert_eq!(provider.bind(&batch, next_submit, &stopped), Ok(()));
        assert_eq!(
            called(),
            [Called::Bind(DEVICE, batch.to_vec(), next_submit)]
        );
        ANSWER.set((VK_ERROR_DEVICE_LOST, 2));
        assert_eq!(
            provider.bind(&batch[..2], NOW, &stopped),
            Err((2, VK_ERROR_DEVICE_LOST))
        );
        assert_eq!(called(), [Called::Bind(DEVICE, batch[..2].to_vec(), NOW)]);
    }

    #[test]
    fn the_driver_is_asked_for_a_pool_and_its_pages_as_um_asks() {
        let provider = driver((VK_SUCCESS, 0));
        let mut pool = 0;
        assert_eq!(
            provider.make_pages(GRAIN, 3 * GRAIN, true, &mut pool),
            VK_SUCCESS
        );
        assert_eq!(pool, DRIVER_POOL);
        assert_eq!(called(), [Called::Make(DEVICE, GRAIN, 3 * GRAIN, 1)]);
        ANSWER.set((VK_ERROR_OUT_OF_DEVICE_MEMORY, 0));
        assert_eq!(
            provider.make_pages(GRAIN, PAGE, false, &mut pool),
            VK_ERROR_OUT_OF_DEVICE_MEMORY
        );
        assert_eq!(called(), [Called::Make(DEVICE, GRAIN, PAGE, 0)]);
        ANSWER.set((VK_SUCCESS, 0));
        let mut two = [VkUnifiedMemoryPagePENGVIN::default(); 2];
        assert_eq!(provider.pages(DRIVER_POOL, 1, &mut two), VK_SUCCESS);
        assert_eq!(two, [driver_page(1), driver_page(2)]);
        assert_eq!(called(), [Called::Get(DEVICE, DRIVER_POOL, 1, 2)]);
        let from = PagesFrom {
            fd: DRM,
            card: true,
        };
        assert_eq!(provider.pages_from(DRIVER_POOL), Some(from));
        ANSWER.set((FAILED, 7));
        let mut bound = 0;
        assert_eq!(provider.free_pages(DRIVER_POOL, &mut bound), FAILED);
        assert_eq!(bound, 7);
        assert_eq!(called(), [Called::Free(DEVICE, DRIVER_POOL)]);
    }

    #[test]
    fn the_driver_is_asked_for_a_descriptor_of_its_memory() {
        let provider = driver((VK_SUCCESS, 9));
        let mut fd = -1;
        assert_eq!(provider.memory_fd(0xfeed, &mut fd), VK_SUCCESS);
        assert_eq!(fd, 9);
        let info = [1_000_074_002, 0, 0xfeed, 0x200];
        assert_eq!(called(), [Called::Fd(DEVICE, info)]);
        ANSWER.set((VK_ERROR_OUT_OF_HOST_MEMORY, 0));
        assert_eq!(
            provider.memory_fd(0xfeed, &mut fd),
            VK_ERROR_OUT_OF_HOST_MEMORY
        );
    }

    #[test]
    fn the_titles_space_is_declared_when_the_arena_holds_it() {
        let declare = |span, at, len| {
            answer(
                span,
                &tag((0, len, at, 0), SPACE, false, std::ptr::null_mut()),
            )
        };
        assert_eq!(declare(SPAN, 4 << 20, SPAN - (4 << 20)), VK_SUCCESS);
        assert_eq!(declare(SPAN, 4 << 20, SPAN), FAILED);
        assert_eq!(declare(SPAN, (4 << 20) + 1, PAGE), FAILED);
        assert_eq!(declare(SPAN, 4 << 20, 0), FAILED);
        assert_eq!(declare(SMALL, 4 << 20, SMALL), FAILED);
        assert_eq!(declare(SMALL, 4 << 20, SMALL - (4 << 20)), VK_SUCCESS);
    }

    #[test]
    fn the_tag_carries_nothing_else_to_the_arena() {
        let absent = VK_ERROR_FEATURE_NOT_PRESENT;
        let ask =
            |request, flags, unmap| answer(SPAN, &tag(request, flags, unmap, std::ptr::null_mut()));
        let bvh64 = VK_MEMORY_ALIAS_BVH64_BIT_RADV;
        let raw_info = VK_MEMORY_ALIAS_RAW_INFO_BIT_RADV;
        for flags in [GIVE, TAKE, TAKE | ON_CARD, raw_info, bvh64, PLACE] {
            for with in [flags, flags | 3, flags | SPACE] {
                assert_eq!(ask((0, PAGE, TITLE, 1), with, false), absent, "{with:#x}");
            }
        }
        assert_eq!(ask((GRAIN, 2 * GRAIN, 0, 0), PAGED, false), absent);
        assert_eq!(
            ask((GRAIN, 2 * GRAIN, 0, 0), PAGED | ON_CARD, false),
            absent
        );
        assert_eq!(ask((0, 0, 1, 0), PAGED, true), absent);
        assert_eq!(ask((0, PAGE, TITLE, 1), 3, false), absent);
        assert_eq!(ask((0, PAGE, TITLE, 1), 0, false), absent);
        assert_eq!(ask((0, 0, TITLE, PAGE), 0, true), absent);
        assert_eq!(ask((0, PAGE, TITLE, 0), SPACE, true), absent);
    }

    #[test]
    fn pools_share_one_descriptor_without_sharing_offsets() {
        let mut ram = Ram::default();
        let first = pool(&mut ram, GRAIN, 2 * GRAIN + PAGE);
        let second = pool(&mut ram, PAGE, 2 * PAGE);
        assert!(first != 0 && second != 0 && first != second);
        let page = |offset, size| VkUnifiedMemoryPagePENGVIN {
            mapOffset: offset,
            size,
            present: 1,
            bound: 0,
        };
        assert_eq!(
            described(&ram, first, 0, 3),
            Ok(vec![
                page(0, GRAIN),
                page(GRAIN, GRAIN),
                page(2 * GRAIN, PAGE)
            ])
        );
        assert_eq!(
            described(&ram, first, 2, 1),
            Ok(vec![page(2 * GRAIN, PAGE)])
        );
        assert_eq!(described(&ram, first, 3, 0), Ok(Vec::new()));
        assert_eq!(described(&ram, first, 2, 2), Err(FAILED));
        assert_eq!(described(&ram, first, 4, 0), Err(FAILED));
        assert_eq!(described(&ram, second + 1, 0, 1), Err(FAILED));
        let size = |pool: u64| {
            let fd = ram.pools[&pool].fd.as_raw_fd();
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::fstat(fd, &mut stat) }, 0);
            (fd, stat.st_size as u64)
        };
        let ((one, bytes), (two, _)) = (size(first), size(second));
        assert_eq!(bytes, 2 * GRAIN + 3 * PAGE);
        assert_eq!(one, two);
        assert_eq!(
            described(&ram, second, 0, 2),
            Ok(vec![
                page(2 * GRAIN + PAGE, PAGE),
                page(2 * GRAIN + 2 * PAGE, PAGE),
            ])
        );
    }

    #[test]
    fn changed_reads_follow_pool_growth_and_fall_back_beyond_the_window() {
        use feed::Title;

        let mut ram = Ram::default();
        let first = pool(&mut ram, PAGE, PAGE);
        let second = pool(&mut ram, PAGE, 2 * PAGE);
        let beyond = pool(&mut ram, PAGE, POOL_WINDOW as u64);
        let mut now = [0; PAGE as usize];
        for (id, offset) in [(first, 0), (second, PAGE), (beyond, POOL_WINDOW as u64 - PAGE)] {
            let bytes: [u8; PAGE as usize] =
                std::array::from_fn(|i| (i as u8).wrapping_add(id as u8));
            let shown = ram.told();
            assert_eq!(shown.write_pool(id, offset, &bytes), Ok(true));
            assert_eq!(shown.read_changed(id, offset, &mut now), Ok(true));
            assert_eq!(now, bytes);
        }
        assert_eq!(ram.free(second, &mut 0), VK_SUCCESS);
        assert_eq!(ram.told().read_changed(second, PAGE, &mut now), Ok(false));
        assert_eq!(ram.told().window.as_ref().unwrap().backed[0].get(), 1);
    }

    #[test]
    fn arena_pool_count_can_exceed_the_process_descriptor_limit() {
        use feed::Title;

        // Also run this test with RLIMIT_NOFILE=1024, the failing NVIDIA run's soft limit.
        let mut ram = Ram::default();
        let first = pool(&mut ram, PAGE, PAGE);
        let fd = ram.pools[&first].fd.as_raw_fd();
        for _ in 0..1200 {
            let id = pool(&mut ram, PAGE, PAGE);
            assert_eq!(ram.pools[&id].fd.as_raw_fd(), fd);
        }

        let last = ram.made;
        assert_eq!(ram.told().write_pool(first, 0, &[1]), Ok(true));
        assert_eq!(ram.told().write_pool(last, 0, &[2]), Ok(true));
        let mut byte = [0];
        assert_eq!(ram.told().read(first, 0, &mut byte), Ok(true));
        assert_eq!(byte, [1]);
        assert_eq!(ram.told().write_pool(first, PAGE - 1, &[3, 4]), Err(FAILED));

        let mut bound = 0;
        assert_eq!(ram.free(first, &mut bound), VK_SUCCESS);
        assert_eq!(ram.told().read(first, 0, &mut byte), Ok(false));
        // Its old file range is a hole, while the neighbouring pools remain usable.
        assert_eq!(
            unsafe { libc::pread(fd, byte.as_mut_ptr().cast(), byte.len(), 0) },
            1
        );
        assert_eq!(byte, [0]);
        assert_eq!(ram.told().read(last, 0, &mut byte), Ok(true));
        assert_eq!(byte, [2]);
    }

    #[test]
    fn the_table_maps_a_pools_pages_at_a_title_address_and_in_its_window() {
        use pengvin_linux::mem::{self, Access, Owner, Place};
        const K64: usize = 0x1_0000;
        let mut ram = Ram::default();
        pool(&mut ram, PAGE, PAGE);
        let pool = pool(&mut ram, GRAIN, 2 * GRAIN);
        let pages = described(&ram, pool, 0, 2).expect("both pages");
        let from = PagesFrom {
            fd: ram.pools[&pool].fd.as_raw_fd(),
            card: false,
        };
        let store = mem::store(crate::um::pool_pages(from, 2 * GRAIN, &pages))
            .expect("the table takes the pool");
        let window = mem::window(store).expect("the pool's window");
        let at = mem::reserve(Place::Anywhere, 2 * K64, K64, Owner::Title).expect("an address");
        let (first, second) = (K64 as u64, GRAIN + K64 as u64);
        mem::map(at, K64, store, first, Access::ReadWrite).expect("the first page is mapped");
        mem::map(at + K64, K64, store, second, Access::ReadWrite)
            .expect("the second page is mapped");
        // SAFETY: read only at the two addresses mapped above and inside the pool's window.
        let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
        // SAFETY: the addresses just mapped.
        unsafe {
            (at as *mut u64).write_volatile(0x006f_6e65);
            ((at + K64) as *mut u64).write_volatile(0x0074_776f);
        }
        assert_eq!((read(at), read(at + K64)), (0x006f_6e65, 0x0074_776f));
        assert_eq!(read(window + first as usize), 0x006f_6e65);
        assert_eq!(read(window + second as usize), 0x0074_776f);
        assert_eq!(read(window), 0, "another part of the first page");
        assert!(
            mem::close(store).is_err(),
            "a store the table shows was closed"
        );
        mem::unmap(at, 2 * K64).expect("unmapped");
        mem::close(store).expect("closed");
        mem::release(at).expect("released");
        let mut bound = 0;
        assert_eq!(ram.free(pool, &mut bound), VK_SUCCESS);
    }

    #[test]
    fn the_feed_finds_the_cpus_views_in_the_table_and_reads_the_pool_by_its_descriptor() {
        use feed::Title;
        use pengvin_linux::mem::{self, Access, Owner, Place};
        const K64: u64 = 0x1_0000;
        let mut ram = Ram::default();
        pool(&mut ram, PAGE, PAGE);
        let pool = pool(&mut ram, GRAIN, 2 * GRAIN);
        let pages = described(&ram, pool, 0, 2).expect("both pages");
        let from = PagesFrom {
            fd: ram.pools[&pool].fd.as_raw_fd(),
            card: false,
        };
        let store = mem::store(crate::um::pool_pages(from, 2 * GRAIN, &pages))
            .expect("the table takes the pool");
        let at = mem::reserve(
            Place::Anywhere,
            2 * K64 as usize,
            K64 as usize,
            Owner::Title,
        )
        .expect("an address");
        let offset = GRAIN + K64;
        mem::map(at, K64 as usize, store, offset, Access::ReadWrite).expect("mapped");
        let ours = |ram: &Ram| -> Vec<View> {
            let views = ram.told().cpu();
            views.into_iter().filter(|view| view.pool == pool).collect()
        };
        assert!(ours(&ram).is_empty(), "a store the feed was not told of");
        let before = ram.told().cpu_generation().unwrap();
        ram.stored(pool, store);
        let mapped = ram.told().cpu_generation().unwrap();
        assert_ne!(before.0, mapped.0);
        let at = at as u64;
        let view = View {
            at,
            end: at + K64,
            pool,
            delta: offset.wrapping_sub(at),
        };
        assert_eq!(ours(&ram), [view]);
        // SAFETY: the address just mapped.
        unsafe { ((at + 8) as *mut u64).write_volatile(0x7061_6765) };
        let mut bytes = [0u8; 8];
        assert_eq!(ram.told().read(pool, offset + 8, &mut bytes), Ok(true));
        assert_eq!(u64::from_le_bytes(bytes), 0x7061_6765);
        assert!(
            ram.told().read(pool, 2 * GRAIN - 4, &mut bytes).is_err(),
            "past the pool's end"
        );
        assert_eq!(ram.told().read(pool + 1, 0, &mut bytes), Ok(false));
        mem::unmap(at as usize, K64 as usize).expect("unmapped");
        assert_ne!(mapped.1, ram.told().cpu_generation().unwrap().1);
        assert!(ours(&ram).is_empty(), "an unmapped view");
        mem::close(store).expect("closed");
        mem::release(at as usize).expect("released");
        let mut bound = 0;
        assert_eq!(ram.free(pool, &mut bound), VK_SUCCESS);
        assert_eq!(ram.told().read(pool, 0, &mut bytes), Ok(false));
        assert!(ram.told().stores.is_empty());
    }

    struct Door {
        arena: Arena<Stub>,
        card: Stub,
        ram: Mutex<Ram>,
        stops: Cell<u32>,
        pool: u64,
    }

    const AT: u64 = 64 << 20;

    impl Door {
        fn new() -> Self {
            let (arena, card) = arena();
            let mut ram = Ram::default();
            let pool = pool(&mut ram, CARD_PAGE, 16 * CARD_PAGE);
            Self {
                arena,
                card,
                ram: Mutex::new(ram),
                stops: Cell::new(0),
                pool,
            }
        }

        fn bind(&self, entries: &[VkUnifiedMemoryBindPENGVIN]) -> Result<(), (usize, VkResult)> {
            bind(&self.arena, &self.ram, entries, &lanes(&self.stops))
        }

        fn page(&self, page: u64, at: u64) -> VkUnifiedMemoryBindPENGVIN {
            pages(at, CARD_PAGE, self.pool, page * CARD_PAGE)
        }

        fn show(&self, at: u64) -> Result<(), (usize, VkResult)> {
            self.bind(&[self.page(0, at)])
        }

        fn hide(&self, at: u64) -> Result<(), (usize, VkResult)> {
            self.bind(&[nothing(at, CARD_PAGE)])
        }

        fn binds(&self) -> Vec<(Vec<Bind>, Vec<(VkSemaphore, u64)>, u64)> {
            self.card.0.lock().unwrap().binds.clone()
        }

        fn told(&self) -> Vec<(u64, u64, u64)> {
            let ram = self.ram.lock().unwrap();
            let told = ram.told();
            let shown = told.card.0.iter();
            shown
                .map(|(&from, &(to, source))| (from, to, source.delta.wrapping_add(from)))
                .collect()
        }

        fn bound(&self) -> Vec<u32> {
            let ram = self.ram.lock().unwrap();
            let pages = described(&ram, self.pool, 0, 16).expect("the pool's pages");
            pages.iter().map(|page| page.bound).collect()
        }

        fn free(&self) -> (VkResult, u32) {
            let mut bound = u32::MAX;
            let freed = self.ram.lock().unwrap().free(self.pool, &mut bound);
            (freed, bound)
        }
    }

    #[test]
    fn the_feed_resolves_both_pager_windows_until_their_views_are_removed() {
        use feed::Title;
        let door = Door::new();
        let twin = AT + 8 * CARD_PAGE;
        assert_eq!(door.bind(&[door.page(0, AT), door.page(0, twin)]), Ok(()));
        let card_at = |at| door.ram.lock().unwrap().told().card(at, at + CARD_PAGE);
        for at in [AT, twin] {
            assert_eq!(
                card_at(at),
                [View {
                    at,
                    end: at + CARD_PAGE,
                    pool: door.pool,
                    delta: 0u64.wrapping_sub(at),
                }]
            );
        }

        assert_eq!(door.hide(twin), Ok(()));
        assert!(card_at(twin).is_empty());
        assert_eq!(door.free(), (FAILED, 0));
        assert_eq!(door.hide(AT), Ok(()));
        assert!(card_at(AT).is_empty());
        assert_eq!(door.free(), (VK_SUCCESS, u32::MAX));

        let next = pool(&mut door.ram.lock().unwrap(), CARD_PAGE, CARD_PAGE);
        assert_eq!(door.bind(&[pages(AT, CARD_PAGE, next, 0)]), Ok(()));
        assert_eq!(card_at(AT)[0].pool, next);
    }

    #[test]
    fn a_pool_the_card_is_shown_is_not_freed_and_names_the_first_page_shown() {
        let door = Door::new();
        let far = AT + 8 * CARD_PAGE;
        assert_eq!(door.bind(&[door.page(3, AT), door.page(1, far)]), Ok(()));
        let two = pages(far + CARD_PAGE, 2 * CARD_PAGE, door.pool, 3 * CARD_PAGE);
        assert_eq!(door.bind(&[two]), Ok(()));
        let mut bound = vec![0; 16];
        (bound[1], bound[3], bound[4]) = (1, 2, 1);
        assert_eq!(door.bound(), bound);
        assert_eq!(door.free(), (FAILED, 1));
        assert_eq!(door.bound(), bound);
        assert_eq!(door.hide(far), Ok(()));
        assert_eq!(door.free(), (FAILED, 3));
        assert_eq!(door.hide(AT), Ok(()));
        assert_eq!(
            door.bind(&[nothing(far + CARD_PAGE, 2 * CARD_PAGE)]),
            Ok(())
        );
        assert_eq!(door.free(), (VK_SUCCESS, u32::MAX));
        assert_eq!(door.free(), (FAILED, u32::MAX));
        assert_eq!(door.show(AT), Err((0, FAILED)));
        let next = pool(&mut door.ram.lock().unwrap(), CARD_PAGE, CARD_PAGE);
        assert!(next != 0 && next != door.pool);
    }

    #[test]
    fn pages_shown_at_an_address_get_a_piece_behind_no_lane() {
        let door = Door::new();
        assert_eq!(door.show(AT), Ok(()));
        let binds = door.binds();
        assert_eq!(binds.len(), 1);
        let (entries, waits, value) = &binds[0];
        assert_eq!(
            (entries.len(), entries[0].at, entries[0].size),
            (1, AT, CARD_PAGE)
        );
        assert!(entries[0].piece.is_some());
        assert_eq!(
            (waits.as_slice(), *value, door.stops.get()),
            (&[][..], 1, 0)
        );
        assert_eq!(door.arena.wait(), Some((CLOCK, 1)));
        assert_eq!(door.show(AT), Ok(()));
        assert_eq!(door.binds().len(), 1);
    }

    #[test]
    fn the_entries_of_one_bind_are_one_bind_on_the_card() {
        let door = Door::new();
        let far = AT + 8 * CARD_PAGE;
        assert_eq!(door.bind(&[door.page(0, AT), door.page(1, far)]), Ok(()));
        let binds = door.binds();
        assert_eq!(binds.len(), 1);
        assert_eq!(
            binds[0].0.iter().map(|bind| bind.at).collect::<Vec<_>>(),
            [AT, far]
        );
        assert_eq!(
            door.told(),
            [(AT, AT + CARD_PAGE, 0), (far, far + CARD_PAGE, CARD_PAGE)]
        );
    }

    #[test]
    fn an_entry_the_arena_cannot_show_fails_the_bind_with_nothing_changed() {
        let door = Door::new();
        let last = SMALL - CARD_PAGE;
        let memory = VkUnifiedMemoryBindPENGVIN {
            flags: VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN,
            ..pages(AT + CARD_PAGE, CARD_PAGE, 0xfeed, 0)
        };
        let refused = [
            (pages(last, 2 * CARD_PAGE, door.pool, 0), FAILED),
            (nothing(SMALL, CARD_PAGE), FAILED),
            (nothing(AT + CARD_PAGE, 0), FAILED),
            (pages(AT + 1, PAGE, door.pool, 0), FAILED),
            (memory, VK_ERROR_FEATURE_NOT_PRESENT),
            (pages(AT + CARD_PAGE, CARD_PAGE, door.pool + 1, 0), FAILED),
            (
                pages(AT + CARD_PAGE, CARD_PAGE, door.pool, 16 * CARD_PAGE),
                FAILED,
            ),
            (pages(AT + CARD_PAGE, PAGE, door.pool, 1), FAILED),
        ];
        for (entry, result) in refused {
            let batch = [door.page(0, AT), entry, nothing(AT, CARD_PAGE)];
            assert_eq!(door.bind(&batch), Err((1, result)), "{entry:?}");
        }
        assert!(door.binds().is_empty() && door.told().is_empty());
        assert_eq!(door.arena.counts(), (0, 0, 0));
        assert_eq!(door.show(last), Ok(()));
        assert_eq!(door.binds().len(), 1);
    }

    #[test]
    fn nothing_shown_sends_nothing_and_pages_shown_again_within_the_window_are_one_replace() {
        let door = Door::new();
        assert_eq!(door.show(AT), Ok(()));
        let first = door.binds()[0].0[0].piece;
        assert_eq!(door.hide(AT), Ok(()));
        assert_eq!(door.binds().len(), 1, "an unmap sends nothing by itself");
        assert!(door.told().is_empty());
        door.card.at(IDLE / 2);
        assert_eq!(door.show(AT), Ok(()));
        let binds = door.binds();
        assert_eq!(binds.len(), 2);
        let (entries, waits, value) = &binds[1];
        assert_eq!((entries.len(), entries[0].at), (1, AT));
        assert!(
            entries[0].piece.is_some() && entries[0].piece != first,
            "a piece of its own"
        );
        assert_eq!(waits.as_slice(), [&[(CLOCK, 1)][..], &LANES[..]].concat());
        assert_eq!((*value, door.stops.get()), (2, 1));
    }

    #[test]
    fn what_shows_nothing_past_the_window_leaves_with_the_next_bind_behind_the_lanes() {
        let door = Door::new();
        let other = AT + 8 * CARD_PAGE;
        assert_eq!(door.show(AT), Ok(()));
        assert_eq!(door.hide(AT), Ok(()));
        door.card.at(IDLE / 2);
        assert_eq!(door.show(other), Ok(()));
        assert_eq!(
            door.binds()[1]
                .0
                .iter()
                .map(|bind| bind.at)
                .collect::<Vec<_>>(),
            [other]
        );
        assert_eq!(door.stops.get(), 0);
        door.card.at(IDLE + Duration::from_secs(1));
        assert_eq!(door.show(other + CARD_PAGE), Ok(()));
        let (entries, waits, value) = door.binds()[2].clone();
        assert!(
            entries.contains(&Bind {
                at: AT,
                size: CARD_PAGE,
                piece: None
            }),
            "{entries:?}"
        );
        assert!(
            entries
                .iter()
                .any(|bind| bind.at == other + CARD_PAGE && bind.piece.is_some())
        );
        assert_eq!(waits, [&[(CLOCK, 2)][..], &LANES[..]].concat());
        assert_eq!((value, door.stops.get()), (3, 1));
    }

    #[test]
    fn other_pages_shown_over_an_address_get_a_new_piece_after_copying_the_old_and_invalidate_the_view()
     {
        let door = Door::new();
        door.bind(&[door.page(0, AT)]).unwrap();
        let old = door.binds()[0].0[0].piece;
        door.arena.changes();
        door.bind(&[door.page(1, AT)]).unwrap();
        assert_eq!(door.binds().len(), 2);
        let new = door.binds()[1].0[0].piece;
        assert!(new.is_some() && new != old);
        assert_eq!(door.stops.get(), 1);
        assert_eq!(door.card.0.lock().unwrap().copies.len(), 1);
        assert_eq!(
            door.arena.changes(),
            [
                feed::Change::Fresh(AT, CARD_PAGE),
                feed::Change::Given(AT, CARD_PAGE)
            ]
        );
        assert_eq!(door.told(), [(AT, AT + CARD_PAGE, CARD_PAGE)]);
    }

    #[test]
    fn a_bind_the_card_refuses_sends_nothing_and_gives_the_same_pieces_when_asked_again() {
        let door = Door::new();
        door.card.0.lock().unwrap().refuse = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        let batch = [nothing(AT + 8 * CARD_PAGE, CARD_PAGE), door.page(0, AT)];
        assert_eq!(door.bind(&batch), Err((1, VK_ERROR_OUT_OF_DEVICE_MEMORY)));
        assert!(door.binds().is_empty());
        assert_eq!(door.arena.wait(), None);
        door.card.0.lock().unwrap().refuse = None;
        door.bind(&batch).unwrap();
        assert_eq!(door.binds().len(), 1);
    }

    #[test]
    fn a_pool_freed_after_a_refused_flush_is_rolled_back_and_freed() {
        let door = Door::new();
        door.card.0.lock().unwrap().refuse = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert_eq!(door.show(AT), Err((0, VK_ERROR_OUT_OF_DEVICE_MEMORY)));
        assert!(door.told().is_empty());
        assert_eq!(door.bound(), vec![0; 16]);
        assert_eq!(door.arena.wait(), None);
        assert_eq!(door.arena.counts(), (0, (CHUNK / CARD_PAGE) as usize, 0));
        assert_eq!(door.free().0, VK_SUCCESS);
    }

    #[test]
    fn a_refused_replace_flush_restores_the_prior_mapping_and_emits_no_change() {
        let door = Door::new();
        door.bind(&[door.page(0, AT)]).unwrap();
        let _ = door.arena.changes();
        door.card.0.lock().unwrap().refuse = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert_eq!(
            door.bind(&[door.page(1, AT)]),
            Err((0, VK_ERROR_OUT_OF_DEVICE_MEMORY))
        );
        assert_eq!(door.told(), [(AT, AT + CARD_PAGE, 0)]);
        assert!(door.arena.changes().is_empty());
    }

    struct Watching {
        card: Stub,
        ram: Arc<Mutex<Ram>>,
        seen: Arc<Mutex<Vec<(&'static str, bool)>>>,
    }

    impl Watching {
        fn saw(&self, what: &'static str) {
            let locked = self.ram.try_lock().is_err();
            self.seen.lock().unwrap().push((what, locked));
        }
    }

    impl Card for Watching {
        fn memory(&mut self, bytes: u64) -> Result<VkDeviceMemory, VkResult> {
            self.card.memory(bytes)
        }

        fn copy(
            &mut self,
            copies: &[super::super::arena::Copy],
            waits: &[(VkSemaphore, u64)],
            signal: u64,
        ) -> Result<(), VkResult> {
            self.saw("copy");
            self.card.copy(copies, waits, signal)
        }

        fn bind(
            &mut self,
            binds: &[Bind],
            waits: &[(VkSemaphore, u64)],
            signal: u64,
        ) -> Result<(), VkResult> {
            self.saw("bind");
            self.card.bind(binds, waits, signal)
        }

        fn reached(&self) -> Result<u64, VkResult> {
            self.card.reached()
        }

        fn now(&self) -> Instant {
            self.saw("now");
            self.card.now()
        }
    }

    #[test]
    fn the_arena_is_told_of_a_bind_under_the_titles_lock_and_binds_with_it_released() {
        let (_, card) = arena();
        let mut ram = Ram::default();
        let pool = pool(&mut ram, CARD_PAGE, 16 * CARD_PAGE);
        let ram = Arc::new(Mutex::new(ram));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let arena = arena_on(Watching {
            card,
            ram: ram.clone(),
            seen: seen.clone(),
        });
        let stops = Cell::new(0);
        let page = |n: u64| pages(AT, CARD_PAGE, pool, n * CARD_PAGE);
        let ask = |entry| {
            assert_eq!(bind(&arena, &ram, &[entry], &lanes(&stops)), Ok(()));
            std::mem::take(&mut *seen.lock().unwrap())
        };
        assert_eq!(ask(page(0)), [("now", false), ("bind", false)]);
        assert_eq!(ask(nothing(AT, CARD_PAGE)), [("now", true)]);
        assert_eq!(ask(page(0)), [("now", false), ("bind", false)]);
        assert_eq!(
            ask(page(1)),
            [
                ("now", true),
                ("now", false),
                ("copy", false),
                ("bind", false)
            ]
        );
        assert_eq!(stops.get(), 2);
    }

    #[test]
    fn pool_reads_retry_interrupts_and_short_reads_and_refuse_eof_or_io_errors() {
        let mut out = [0; 5];
        let mut step = 0;
        assert_eq!(
            read_full(&mut out, 17, |out, offset| {
                step += 1;
                if step == 1 {
                    return Err(std::io::Error::from_raw_os_error(libc::EINTR));
                }
                assert_eq!(offset, 17 + 2 * (step - 2) as u64);
                let len = out.len().min(2);
                out[..len].fill(7);
                Ok(len)
            }),
            Ok(())
        );
        assert_eq!(out, [7; 5]);
        assert_eq!(
            read_full(&mut out, 0, |_, _| Ok(0)),
            Err(VK_ERROR_MEMORY_MAP_FAILED)
        );
        assert_eq!(
            read_full(&mut out, 0, |_, _| Err(std::io::Error::from_raw_os_error(
                libc::EIO
            ))),
            Err(VK_ERROR_MEMORY_MAP_FAILED)
        );
    }

    struct Uploads(std::rc::Rc<RefCell<Vec<u8>>>);
    impl feed::Copies for Uploads {
        fn budget(&self) -> usize {
            CARD_PAGE as usize
        }
        fn send(
            &mut self,
            staged: &[u8],
            regions: &[feed::Region],
            zeros: &[(u64, u64)],
            _: &[(VkSemaphore, u64)],
            _: u64,
        ) -> Result<feed::SendResult, VkResult> {
            for &(dst, len) in zeros {
                let at = (dst - AT) as usize;
                self.0.borrow_mut()[at..at + len as usize].fill(0);
            }
            for region in regions {
                let from = region.from as usize;
                let at = (region.at - AT) as usize;
                self.0.borrow_mut()[at..at + region.len as usize]
                    .copy_from_slice(&staged[from..from + region.len as usize]);
            }
            Ok(feed::SendResult::Ok)
        }
    }
    struct Unwatched;
    impl feed::Watch for Unwatched {
        fn written(&mut self, _: &mut feed::WatchRun) -> feed::Written {
            feed::Written::All
        }
    }

    #[test]
    fn feed_reads_leave_holes_sparse_even_when_the_watch_lists_them() {
        use feed::Title;
        use std::os::unix::fs::MetadataExt;

        let mut ram = Ram::default();
        let id = pool(&mut ram, PAGE, 2 * PAGE);
        let file = std::fs::File::from(ram.pools[&id].fd.try_clone().unwrap());
        let source = Source {
            pool: id,
            delta: AT.wrapping_neg(),
        };
        let cpu = ram.told().cpu_generation().unwrap().0;
        ram.told().update_card(&[(AT, AT + PAGE, Some(source))]);
        assert_eq!(ram.told().cpu_generation().unwrap().0, cpu);
        let uploads = Uploads(std::rc::Rc::new(RefCell::new(vec![0; PAGE as usize])));
        let feed = Feed::new(uploads, Unwatched, CLOCK);
        let flush = |changes: Vec<feed::Change>| {
            feed.flush(
                &|| (changes.clone(), None),
                &|| Ok(vec![]),
                &|then| then(&*ram.told()),
            )
            .unwrap();
        };
        flush(vec![feed::Change::Given(AT, PAGE)]);
        feed.announce(AT, AT + PAGE);
        flush(vec![]);
        feed.claim(AT, AT + PAGE);
        flush(vec![]);
        assert_eq!(file.metadata().unwrap().blocks(), 0);

        // The first scan can list every page committed before the watch began.
        let mut now = [0; PAGE as usize];
        let shown = ram.told();
        assert_eq!(shown.read_changed(id, 0, &mut now), Ok(true));
        assert_eq!(file.metadata().unwrap().blocks(), 0);
        for value in [7, 9] {
            assert_eq!(shown.write_pool(id, 0, &[value]), Ok(true));
            assert_eq!(shown.read_changed(id, 0, &mut now), Ok(true));
            assert_eq!(now[0], value);
        }
        assert_eq!(shown.window.as_ref().unwrap().backed[0].get(), 1);

        // A mapped read starting in the cached page would fault in the next hole.
        let blocks = file.metadata().unwrap().blocks();
        assert_eq!(shown.read_changed(id, 8, &mut now), Ok(true));
        assert!(now.iter().all(|&b| b == 0));
        assert_eq!(file.metadata().unwrap().blocks(), blocks);
    }

    #[test]
    fn replacing_or_remapping_one_view_keeps_the_shared_piece_and_neighbours_gpu_writes() {
        for mode in 0..3 {
            let (arena, card) = arena();
            let uploaded = std::rc::Rc::new(RefCell::new(vec![0; CARD_PAGE as usize]));
            let memory = ArenaMemory::new(
                arena,
                Feed::new(Uploads(uploaded.clone()), Unwatched, 0xfeed),
            );
            let one = pool(&mut memory.ram(), PAGE, CARD_PAGE);
            let two = pool(&mut memory.ram(), PAGE, CARD_PAGE);
            let write = |pool, bytes: &[u8]| {
                assert_eq!(
                    feed::Title::write_pool(&*memory.ram().told(), pool, 0, bytes),
                    Ok(true)
                );
            };
            write(one, &vec![17; CARD_PAGE as usize]);
            write(two, &vec![19; CARD_PAGE as usize]);
            let stops = Cell::new(0);
            let bind = |entries: &[VkUnifiedMemoryBindPENGVIN]| {
                super::bind(&memory.arena, &memory.ram, entries, &lanes(&stops)).unwrap()
            };
            bind(&[pages(AT, CARD_PAGE, one, 0)]);
            memory.card_waits(&|| Ok(Vec::new())).unwrap();
            uploaded.borrow_mut()[PAGE as usize..2 * PAGE as usize].fill(219);
            uploaded.borrow_mut()[..PAGE as usize].fill(220);
            if mode != 0 {
                bind(&[nothing(AT, PAGE)]);
            }
            let new_pool = if mode == 2 { one } else { two };
            bind(&[pages(AT, PAGE, new_pool, 0)]);
            memory.card_waits(&|| Ok(Vec::new())).unwrap();
            assert_eq!(
                &uploaded.borrow()[..PAGE as usize],
                vec![if mode == 2 { 17 } else { 19 }; PAGE as usize].as_slice()
            );
            assert_eq!(
                &uploaded.borrow()[PAGE as usize..2 * PAGE as usize],
                vec![219; PAGE as usize].as_slice()
            );
            let sent = card.0.lock().unwrap();
            if mode == 0 {
                assert_eq!(sent.copies.len(), 1);
                assert_eq!(sent.binds.len(), 2);
                let old = sent.binds[0].0[0].piece.unwrap();
                let new = sent.binds[1].0[0].piece.unwrap();
                assert_ne!(new, old);
                assert_eq!(
                    sent.copies[0].0,
                    [super::super::arena::Copy {
                        at: AT,
                        size: CARD_PAGE,
                        to: new,
                    }]
                );
                assert_eq!(sent.copies[0].2, 2);
                assert_eq!(sent.binds[1].1, [(CLOCK, 2)]);
                assert_eq!(sent.binds[1].2, 3);
                assert_eq!(stops.get(), 1);
            } else {
                assert!(sent.copies.is_empty());
                assert_eq!(sent.binds.len(), 1);
                assert_eq!(stops.get(), 0);
            }
        }
    }

    #[test]
    fn feed_flush_during_refused_replace_stages_only_old_pool_bytes() {
        let (arena, card) = arena();
        let uploaded = std::rc::Rc::new(RefCell::new(vec![0; CARD_PAGE as usize]));
        let memory = ArenaMemory::new(
            arena,
            Feed::new(Uploads(uploaded.clone()), Unwatched, 0xfeed),
        );
        let old_pool = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let new_pool = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let write = |pool, bytes: &[u8]| {
            assert_eq!(
                feed::Title::write_pool(&*memory.ram().told(), pool, 0, bytes),
                Ok(true)
            );
        };
        write(old_pool, &vec![0x11; CARD_PAGE as usize]);
        write(new_pool, &vec![0x22; CARD_PAGE as usize]);
        let stops = Cell::new(0);
        super::bind(
            &memory.arena,
            &memory.ram,
            &[pages(AT, CARD_PAGE, old_pool, 0)],
            &lanes(&stops),
        )
        .unwrap();
        memory.card_waits(&|| Ok(Vec::new())).unwrap();
        assert_eq!(
            &uploaded.borrow()[..PAGE as usize],
            vec![0x11; PAGE as usize].as_slice()
        );

        write(old_pool, &vec![0x33; CARD_PAGE as usize]);
        memory.feed.announce(AT, AT + PAGE);

        card.0.lock().unwrap().refuse = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        let flushed_in_stop = Cell::new(false);
        let result = super::bind(
            &memory.arena,
            &memory.ram,
            &[pages(AT, CARD_PAGE, new_pool, 0)],
            &|send| {
                memory.card_waits(&|| Ok(Vec::new())).unwrap();
                flushed_in_stop.set(true);
                send(&[]);
                Ok(())
            },
        );
        assert_eq!(result, Err((0, VK_ERROR_OUT_OF_DEVICE_MEMORY)));
        assert!(flushed_in_stop.get());
        assert_eq!(
            &uploaded.borrow()[..PAGE as usize],
            vec![0x33; PAGE as usize].as_slice(),
            "feed staged bytes from the replacement pool before the bind was accepted"
        );
    }
    #[test]
    fn on_the_card_replacing_one_view_feeds_it_and_keeps_a_neighbours_gpu_writes() {
        use super::super::arena::tests::{
            DESTINATION, copy, finish, for_the_cpu, host_buffer, no_lanes, on_the_card, read, send,
        };
        let (ctx, arena, page) = on_the_card(SMALL, IDLE);
        assert!(page >= 2 * PAGE, "no shared arena page: {page} bytes");
        let (copies, clock) = feed::VkCopies::new(feed::On {
            device: ctx.device,
            dev: &ctx.dev,
            queue: ctx.transfer_queue().clone(),
            memory: &ctx.memory_properties,
            arena: arena.buffer(),
            origin: arena.origin(),
        })
        .unwrap();
        let memory = ArenaMemory::new(arena, Feed::new(copies, Unwatched, clock));
        let one = pool(&mut memory.ram(), PAGE, page);
        let two = pool(&mut memory.ram(), PAGE, page);
        for (pool, byte) in [(one, 17u8), (two, 19u8)] {
            let bytes = vec![byte; page as usize];
            assert_eq!(
                feed::Title::write_pool(&*memory.ram().told(), pool, 0, &bytes),
                Ok(true)
            );
        }
        bind(
            &memory.arena,
            &memory.ram,
            &[pages(AT, page, one, 0)],
            &no_lanes,
        )
        .unwrap();
        let CardWaits::Ready(waits) = memory.card_waits(&|| Ok(Vec::new())).unwrap() else {
            panic!("ring unexpectedly full");
        };
        let bytes = vec![219u8; PAGE as usize];
        let wrote = send(ctx, ctx.graphics_queue(), &waits, &[], |cmd| unsafe {
            (ctx.dev.cmd_update_buffer)(
                cmd,
                memory.arena.buffer(),
                AT + PAGE,
                PAGE,
                bytes.as_ptr().cast(),
            );
        });
        finish(ctx, wrote);
        bind(
            &memory.arena,
            &memory.ram,
            &[pages(AT, PAGE, two, 0)],
            &no_lanes,
        )
        .unwrap();
        assert_eq!(memory.arena.wait(), Some((memory.arena.clock(), 3)));
        assert_eq!(memory.arena.counts().2, 1);
        let CardWaits::Ready(waits) = memory.card_waits(&|| Ok(Vec::new())).unwrap() else {
            panic!("ring unexpectedly full");
        };
        let back = host_buffer(ctx, 2 * PAGE, DESTINATION);
        let readback = send(ctx, ctx.graphics_queue(), &waits, &[], |cmd| {
            copy(
                ctx,
                cmd,
                (memory.arena.buffer(), AT),
                (back.buffer, 0),
                2 * PAGE,
            );
            for_the_cpu(ctx, cmd);
        });
        finish(ctx, readback);
        assert_eq!(
            &read(&back, 2 * PAGE)[..PAGE as usize],
            vec![19; PAGE as usize].as_slice()
        );
        assert_eq!(&read(&back, 2 * PAGE)[PAGE as usize..], bytes.as_slice());
        ctx.destroy_buffer_alloc(back);
        unsafe {
            memory.feed.destroy();
            memory.arena.destroy();
        }
    }

    #[test]
    fn sub_page_and_unaligned_views_keep_private_pieces_while_whole_aligned_views_share() {
        let door = Door::new();
        let second = AT + 4 * CARD_PAGE;
        let third = AT + 8 * CARD_PAGE;
        let fourth = AT + 12 * CARD_PAGE;

        door.bind(&[door.page(0, AT), door.page(0, second)])
            .unwrap();
        assert_eq!(door.arena.pieces(), 1);
        assert_eq!(door.arena.bound(AT), door.arena.bound(second));

        door.bind(&[
            pages(third, PAGE, door.pool, 0),
            pages(fourth, CARD_PAGE, door.pool, PAGE),
        ])
        .unwrap();
        assert_eq!(door.arena.pieces(), 3);
        assert_ne!(door.arena.bound(third), door.arena.bound(AT));
        assert_ne!(door.arena.bound(fourth), door.arena.bound(AT));
        assert_ne!(door.arena.bound(third), door.arena.bound(fourth));
    }

    struct Sent(SentRegions);
    impl feed::Copies for Sent {
        fn budget(&self) -> usize {
            2 * CARD_PAGE as usize
        }
        fn send(
            &mut self,
            _: &[u8],
            regions: &[feed::Region],
            zeros: &[(u64, u64)],
            _: &[(VkSemaphore, u64)],
            _: u64,
        ) -> Result<feed::SendResult, VkResult> {
            let mut sent = self.0.borrow_mut();
            sent.extend(regions.iter().map(|region| (region.at, region.len)));
            sent.extend_from_slice(zeros);
            Ok(feed::SendResult::Ok)
        }
    }

    type SentRegions = std::rc::Rc<RefCell<Vec<(u64, u64)>>>;

    type SentMemory = ArenaMemory<Stub, Sent, Unwatched>;

    fn sent_memory() -> (SentMemory, SentRegions) {
        let (arena, _card) = arena();
        let sent = SentRegions::default();
        let memory = ArenaMemory::new(arena, Feed::new(Sent(sent.clone()), Unwatched, 0xfeed));
        (memory, sent)
    }

    fn give(memory: &SentMemory, entries: &[VkUnifiedMemoryBindPENGVIN]) {
        super::bind(&memory.arena, &memory.ram, entries, &lanes(&Cell::new(0))).unwrap();
    }

    fn fed(memory: &SentMemory) {
        memory.card_waits(&|| Ok(Vec::new())).unwrap();
    }

    #[test]
    fn standing_waits_name_the_last_bind_and_copy_without_sending_or_taking_changes() {
        let (memory, sent) = sent_memory();
        let one = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let two = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let other = AT + 4 * CARD_PAGE;
        assert!(memory.standing_waits().is_empty());

        give(&memory, &[pages(AT, CARD_PAGE, one, 0)]);
        let bound = memory.arena.wait().expect("the bind has a point");
        assert_eq!(memory.standing_waits(), [bound]);
        assert!(sent.borrow().is_empty(), "standing waits sent a copy");

        let CardWaits::Ready(waits) = memory.card_waits(&|| Ok(Vec::new())).unwrap() else {
            panic!("ring unexpectedly full");
        };
        assert_eq!(*sent.borrow(), [(AT, CARD_PAGE)]);
        assert_eq!(memory.standing_waits(), waits);

        give(&memory, &[pages(other, CARD_PAGE, two, 0)]);
        let rebound = memory.arena.wait().expect("the bind has a point");
        assert_ne!(rebound, bound);
        assert_eq!(memory.standing_waits(), [rebound, waits[1]]);
        fed(&memory);
        assert_eq!(*sent.borrow(), [(AT, CARD_PAGE), (other, CARD_PAGE)]);
    }

    #[test]
    fn aliases_sharing_a_piece_are_sent_once_and_views_on_their_own_pieces_each() {
        let (memory, sent) = sent_memory();
        let shared = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let (other, third, fourth) = (AT + 4 * CARD_PAGE, AT + 8 * CARD_PAGE, AT + 12 * CARD_PAGE);
        give(
            &memory,
            &[
                pages(AT, CARD_PAGE, shared, 0),
                pages(other, CARD_PAGE, shared, 0),
            ],
        );
        fed(&memory);
        assert_eq!(*sent.borrow(), [(AT, CARD_PAGE)]);

        sent.borrow_mut().clear();
        give(
            &memory,
            &[
                pages(third, PAGE, shared, 0),
                pages(fourth, PAGE, shared, 0),
            ],
        );
        fed(&memory);
        assert_eq!(*sent.borrow(), [(third, PAGE), (fourth, PAGE)]);
    }

    #[test]
    fn an_alias_joining_a_piece_one_holder_hid_a_slice_of_before_sends_nothing() {
        let (memory, sent) = sent_memory();
        let shared = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let (other, third) = (AT + 4 * CARD_PAGE, AT + 8 * CARD_PAGE);
        give(
            &memory,
            &[
                pages(AT, CARD_PAGE, shared, 0),
                pages(other, CARD_PAGE, shared, 0),
            ],
        );
        give(&memory, &[nothing(AT, PAGE)]);
        fed(&memory);

        sent.borrow_mut().clear();
        give(&memory, &[pages(third, CARD_PAGE, shared, 0)]);
        fed(&memory);
        assert_eq!(memory.arena.bound(third), memory.arena.bound(other));
        assert_eq!(*sent.borrow(), []);
    }

    #[test]
    fn an_alias_taking_the_piece_its_sole_holder_leaves_in_the_same_bind_sends_nothing() {
        let (memory, sent) = sent_memory();
        let shared = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let other = AT + 4 * CARD_PAGE;
        give(&memory, &[pages(AT, CARD_PAGE, shared, 0)]);
        fed(&memory);
        let piece = memory.arena.bound(AT);

        sent.borrow_mut().clear();
        give(
            &memory,
            &[nothing(AT, CARD_PAGE), pages(other, CARD_PAGE, shared, 0)],
        );
        fed(&memory);
        assert_eq!(memory.arena.bound(other), piece);
        assert_eq!(*sent.borrow(), []);
        assert_eq!(memory.feed.shadowed().0, [(other, other + CARD_PAGE)]);
    }

    #[test]
    fn a_slice_shown_again_at_one_alias_sends_nothing_over_what_the_card_wrote_through_another() {
        let (memory, sent) = sent_memory();
        let shared = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let other = AT + 4 * CARD_PAGE;
        give(
            &memory,
            &[
                pages(AT, CARD_PAGE, shared, 0),
                pages(other, CARD_PAGE, shared, 0),
            ],
        );
        fed(&memory);
        assert_eq!(memory.arena.bound(AT), memory.arena.bound(other));

        give(&memory, &[nothing(AT, PAGE)]);
        fed(&memory);
        // What the card writes through `other` there is only in the shared piece.
        sent.borrow_mut().clear();
        give(&memory, &[pages(AT, PAGE, shared, 0)]);
        fed(&memory);
        assert_eq!(memory.arena.bound(AT), memory.arena.bound(other));
        assert_eq!(*sent.borrow(), []);
    }

    #[test]
    fn an_alias_joining_a_piece_whose_holder_hides_a_slice_in_the_same_bind_sends_nothing() {
        let (memory, sent) = sent_memory();
        let shared = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let (other, third) = (AT + 4 * CARD_PAGE, AT + 8 * CARD_PAGE);
        give(
            &memory,
            &[
                pages(AT, CARD_PAGE, shared, 0),
                pages(other, CARD_PAGE, shared, 0),
            ],
        );
        fed(&memory);
        // What the card writes through `other` there is only in the shared piece.
        sent.borrow_mut().clear();
        give(
            &memory,
            &[nothing(AT, PAGE), pages(third, CARD_PAGE, shared, 0)],
        );
        fed(&memory);
        assert_eq!(memory.arena.bound(third), memory.arena.bound(other));
        assert_eq!(*sent.borrow(), []);
    }

    #[test]
    fn replacing_an_alias_with_a_new_pool_does_not_lend_its_old_shadow_to_a_co_binder() {
        let (memory, sent) = sent_memory();
        let old_pool = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let new_pool = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let other = AT + 4 * CARD_PAGE;
        give(&memory, &[pages(AT, CARD_PAGE, old_pool, 0)]);
        fed(&memory);

        sent.borrow_mut().clear();
        give(
            &memory,
            &[
                pages(AT, CARD_PAGE, new_pool, 0),
                pages(other, CARD_PAGE, new_pool, 0),
            ],
        );
        give(&memory, &[nothing(AT, CARD_PAGE)]);
        fed(&memory);
        assert_eq!(*sent.borrow(), [(other, CARD_PAGE)]);
    }

    #[test]
    fn a_later_bind_joining_a_replaced_alias_before_flush_does_not_inherit_the_replaced_shadow() {
        let (memory, sent) = sent_memory();
        let old_pool = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let new_pool = pool(&mut memory.ram(), PAGE, CARD_PAGE);
        let other = AT + 4 * CARD_PAGE;
        give(&memory, &[pages(AT, CARD_PAGE, old_pool, 0)]);
        fed(&memory);

        sent.borrow_mut().clear();
        give(&memory, &[nothing(AT, CARD_PAGE)]);
        give(&memory, &[pages(AT, CARD_PAGE, new_pool, 0)]);
        give(&memory, &[pages(other, CARD_PAGE, new_pool, 0)]);
        give(&memory, &[nothing(AT, CARD_PAGE)]);
        fed(&memory);
        assert_eq!(*sent.borrow(), [(other, CARD_PAGE)]);
    }

    #[test]
    fn completing_an_aligned_view_shares_its_piece_with_a_second_alias() {
        let door = Door::new();
        let second = AT + 4 * CARD_PAGE;

        door.bind(&[pages(AT, PAGE, door.pool, 0)]).unwrap();
        let first = door.arena.bound(AT);

        door.bind(&[
            pages(AT + PAGE, CARD_PAGE - PAGE, door.pool, PAGE),
            door.page(0, second),
        ])
        .unwrap();
        assert_eq!(door.arena.bound(AT), first);
        assert_eq!(door.arena.bound(second), first);
        assert_eq!(door.arena.pieces(), 1);
        assert_eq!(
            door.binds().last().unwrap().0,
            [Bind {
                at: second,
                size: CARD_PAGE,
                piece: first,
            }]
        );
        assert!(door.card.0.lock().unwrap().copies.is_empty());
    }

    #[test]
    fn on_the_card_bytes_written_through_one_alias_are_read_through_another() {
        use super::super::arena::tests::{
            DESTINATION, copy, finish, for_a_copy, for_the_cpu, host_buffer, no_lanes, on_the_card,
            read, send,
        };
        let (ctx, arena, page) = on_the_card(SMALL, IDLE);
        assert!(page >= 2 * PAGE, "no shared arena page: {page} bytes");
        let (copies, clock) = feed::VkCopies::new(feed::On {
            device: ctx.device,
            dev: &ctx.dev,
            queue: ctx.transfer_queue().clone(),
            memory: &ctx.memory_properties,
            arena: arena.buffer(),
            origin: arena.origin(),
        })
        .unwrap();
        let memory = ArenaMemory::new(arena, Feed::new(copies, Unwatched, clock));
        let p = pool(&mut memory.ram(), PAGE, page);
        let initial = vec![0x11u8; page as usize];
        assert_eq!(
            // SAFETY: `initial` is `initial.len()` live bytes, and the pool's descriptor is open
            // while `memory` holds the pool.
            unsafe {
                libc::pwrite(
                    memory.ram().pools[&p].fd.as_raw_fd(),
                    initial.as_ptr().cast(),
                    initial.len(),
                    0,
                )
            },
            initial.len() as isize
        );

        let a = AT;
        let b = AT + 4 * page;
        bind(&memory.arena, &memory.ram, &[pages(a, page, p, 0)], &no_lanes).unwrap();
        let CardWaits::Ready(waits) = memory.card_waits(&|| Ok(Vec::new())).unwrap() else {
            panic!("ring unexpectedly full");
        };
        assert_eq!(memory.arena.pieces(), 1);

        let from_a = vec![0xABu8; PAGE as usize];
        let wrote_a = send(ctx, ctx.graphics_queue(), &waits, &[], |cmd| {
            // SAFETY: `cmd` is recording, the update copies `from_a` while it is live, and
            // `[a + PAGE, a + 2 * PAGE)` is inside the `page` bound at `a`, as `page >= 2 * PAGE`.
            unsafe {
                (ctx.dev.cmd_update_buffer)(
                    cmd,
                    memory.arena.buffer(),
                    a + PAGE,
                    PAGE,
                    from_a.as_ptr().cast(),
                );
            }
        });
        // A fence wait orders the host, not later device reads: each readback on this queue
        // starts with a transfer-write to transfer-read barrier over what was submitted before.
        finish(ctx, wrote_a);

        let bytes_before = memory.feed.counts().2.bytes;
        bind(&memory.arena, &memory.ram, &[pages(b, page, p, 0)], &no_lanes).unwrap();
        assert_eq!(memory.arena.pieces(), 1, "both aliases share one card piece");
        assert_eq!(memory.arena.counts().0, 2, "two addresses bound");
        let CardWaits::Ready(waits) = memory.card_waits(&|| Ok(Vec::new())).unwrap() else {
            panic!("ring unexpectedly full");
        };
        assert_eq!(
            memory.feed.counts().2.bytes,
            bytes_before,
            "joining a live alias sends nothing whole"
        );

        let back = host_buffer(ctx, 2 * PAGE, DESTINATION);
        let read_b = send(ctx, ctx.graphics_queue(), &waits, &[], |cmd| {
            for_a_copy(ctx, cmd);
            copy(
                ctx,
                cmd,
                (memory.arena.buffer(), b),
                (back.buffer, 0),
                2 * PAGE,
            );
            for_the_cpu(ctx, cmd);
        });
        finish(ctx, read_b);
        assert_eq!(&read(&back, 2 * PAGE)[..PAGE as usize], &initial[..PAGE as usize]);
        assert_eq!(&read(&back, 2 * PAGE)[PAGE as usize..], from_a.as_slice());

        let from_b = vec![0xCDu8; PAGE as usize];
        let wrote_b = send(ctx, ctx.graphics_queue(), &[], &[], |cmd| {
            // SAFETY: `cmd` is recording, the update copies `from_b` while it is live, and
            // `[b, b + PAGE)` is inside the `page` bound at `b`.
            unsafe {
                (ctx.dev.cmd_update_buffer)(
                    cmd,
                    memory.arena.buffer(),
                    b,
                    PAGE,
                    from_b.as_ptr().cast(),
                );
            }
        });
        finish(ctx, wrote_b);
        let read_a = send(ctx, ctx.graphics_queue(), &[], &[], |cmd| {
            for_a_copy(ctx, cmd);
            copy(
                ctx,
                cmd,
                (memory.arena.buffer(), a),
                (back.buffer, 0),
                2 * PAGE,
            );
            for_the_cpu(ctx, cmd);
        });
        finish(ctx, read_a);
        assert_eq!(&read(&back, 2 * PAGE)[..PAGE as usize], from_b.as_slice());
        assert_eq!(&read(&back, 2 * PAGE)[PAGE as usize..], from_a.as_slice());

        ctx.destroy_buffer_alloc(back);
        // SAFETY: every submission naming the arena's buffer has finished, `memory` is not used
        // again, and the feed's copies, which name that buffer, go first.
        unsafe {
            memory.feed.destroy();
            memory.arena.destroy();
        }
    }

    #[test]
    fn ranges_coalesce_adjacent_equal_entries_and_split_on_removal() {
        let mut ranges = Ranges::default();
        let a = Source { pool: 1, delta: 0 };
        let b = Source { pool: 2, delta: 0 };
        ranges.insert_coalesced(0, PAGE, a);
        ranges.insert_coalesced(2 * PAGE, 3 * PAGE, a);
        ranges.insert_coalesced(PAGE, 2 * PAGE, a);
        assert_eq!(ranges.over(0, 4 * PAGE), vec![(0, 3 * PAGE, a)]);
        assert_eq!(ranges.0.len(), 1);

        ranges.insert_coalesced(3 * PAGE, 4 * PAGE, b);
        assert_eq!(ranges.0.len(), 2);

        ranges.remove(PAGE, 2 * PAGE);
        assert_eq!(
            ranges.over(0, 4 * PAGE),
            vec![(0, PAGE, a), (2 * PAGE, 3 * PAGE, a), (3 * PAGE, 4 * PAGE, b)]
        );
    }

    #[test]
    fn adjacent_sub_grain_binds_keep_bound_count_while_coalescing_feed_views() {
        let door = Door::new();
        door.bind(&[
            pages(AT, PAGE, door.pool, 0),
            pages(AT + PAGE, PAGE, door.pool, PAGE),
        ])
        .unwrap();
        let mut page_info = [VkUnifiedMemoryPagePENGVIN::default()];
        assert_eq!(
            door.ram.lock().unwrap().pages(door.pool, 0, &mut page_info),
            VK_SUCCESS
        );
        assert_eq!(
            page_info[0].bound, 2,
            "Ram::pages must count both bind entries in the same grain"
        );
        let views = feed::Title::card(&*door.ram.lock().unwrap().told(), AT, AT + CARD_PAGE);
        assert_eq!(
            views,
            vec![View {
                at: AT,
                end: AT + 2 * PAGE,
                pool: door.pool,
                delta: 0u64.wrapping_sub(AT),
            }],
            "Title::card coalesces adjacent equal-source entries"
        );
    }

    #[test]
    fn shown_sparse_run_skips_memfd_holes_and_bounds_written_data_runs() {
        let mut ram = Ram::default();
        let mut pool = 0;
        assert_eq!(ram.make(PAGE, 10 * PAGE, &mut pool), VK_SUCCESS);
        {
            let told = ram.told();
            assert_eq!(
                feed::Title::sparse_run(&*told, pool, 0, 10 * PAGE),
                Some((true, 10 * PAGE))
            );
            assert_eq!(
                feed::Title::write_pool(&*told, pool, 5 * PAGE + 12, &[0xAB, 0xCD]),
                Ok(true)
            );
            assert_eq!(
                feed::Title::sparse_run(&*told, pool, 0, 10 * PAGE),
                Some((true, 5 * PAGE))
            );
            assert_eq!(
                feed::Title::sparse_run(&*told, pool, 5 * PAGE, 10 * PAGE),
                Some((false, 6 * PAGE))
            );
            // Sub-page end must not panic in clamp.
            assert_eq!(
                feed::Title::sparse_run(&*told, pool, 5 * PAGE, 5 * PAGE + 100),
                Some((false, 5 * PAGE + 100))
            );
            assert_eq!(
                feed::Title::sparse_run(&*told, pool, 6 * PAGE, 10 * PAGE),
                Some((true, 10 * PAGE))
            );
            assert_eq!(feed::Title::sparse_run(&*told, pool + 99, 0, PAGE), None);
        }
    }
}
