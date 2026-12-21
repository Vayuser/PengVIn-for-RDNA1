//! The GPU side works from CPU addresses (unified memory), so memory types and bandwidth classes change nothing here;
//! what constrains addresses (alignment, 2 MiB pages, address-bit limits) is honoured.
#![allow(non_snake_case)]
// Title code passes pointers the real API would trust.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use pengvin_probe::{Mutex, MutexGuard};

use pengvin_win32::winmem::{
    BOOL, HANDLE, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_FREE,
    MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER,
    MEMORY_BASIC_INFORMATION, MemExtendedParameterAddressRequirements, PAGE_NOACCESS,
    PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};

use pengvin_win32::thread::GetCurrentProcess;

use super::xgameruntime::put;
use crate::{HleModule, hle_export};

mod bind;
mod small;
pub(crate) mod history;

const MIB: usize = 1 << 20;

static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

/// 2 MiB pages; the host reads this bit as large pages, which need a privilege.
const PAGES_2M: u32 = 0x2000_0000;
/// With `PAGES_2M`: 64 KiB pages; the host reads it as AWE memory.
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// The host's protection constants and `PAGE_GUARD`; above them the console adds GPU access bits (0x800-0x40000).
/// Write-combining and uncached are dropped too: our GPU side reads this memory through the CPU.
const HOST_PROTECTION: u32 = 0x1ff;
/// XMem flags of memory both processors reach: all of ours.
const GRAPHICS: u64 = 3;
/// XMem flag bit of 32-bit graphics memory.
const ADDRESS_32BIT: u64 = 4;
/// XMem flags of the title's graphics heap, committed or asked for as parts of a split placeholder.
const GRAPHICS_HEAP: u64 = 0x27;
/// XMem flag bit of memory the GPU reaches: set in every reservation the title has the card read
/// (flags 0x3, 0x7, 0x23, 0x27, 0x183, 0x283), clear in the ones it asks for at protection 0x4
/// (0x21, 0x181).
const GPU_FLAG: u64 = 2;
/// The console's GPU access bits of a protection (0x800 no access, 0x1000 read-only, 0x2000
/// read-write, 0x8000 execute and the ones above): all above the host's and write-combined.
const GPU_PROTECTION: u32 = !0x7ff;

/// Asked for with no GPU access in either its XMem flags or its protection (the title's 24 GiB staging placeholder at protection 0x4, flags 0x21, which the card never reaches).
fn cpu_only_memory(protect: u32, flags: u64) -> bool {
    flags & GPU_FLAG == 0 && protect & GPU_PROTECTION == 0
}

fn is_graphics_heap_commit(kind: u32, flags: u64) -> bool {
    kind & MEM_COMMIT != 0 && flags == GRAPHICS_HEAP
}

/// First and last address XMem `flags` allow: the low 4 GiB for 32-bit memory; else from 4 GiB (kept for 32-bit requests) up to 46 down to 40 bits
/// from the field at bit 12, or 40 bits without one: the console keeps title memory there, and the title's BVH builder refuses ray-tracing
/// structures above it (the title asks for its GPU heap with no field). Decision 0001.
fn address_range(flags: u64) -> (usize, usize) {
    let space = Some(pengvin_gpu::um::SPACE);
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (space.map_or(0, |s| s.0), u32::MAX as usize),
    };
    (
        1 << 32,
        ((1 << bits) - 1).min(space.map_or(usize::MAX, |s| s.1 - 1)),
    )
}

pub(crate) extern "win64" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    virtual_alloc(base, size, kind, flags, protect, false)
}

/// `XMemVirtualAlloc`; with `on_demand`, committed graphics memory is only reserved, at the
/// address and alignment it would have had, for `crate::slot2` to back chunk by chunk.
pub(crate) fn virtual_alloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
    on_demand: bool,
) -> *mut c_void {
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let asked = protect;
    assert!(
        base.is_null() || asked & HOST_PROTECTION == PAGE_NOACCESS
            || !pengvin_gpu::gpu_only::touches(base as usize, size),
        "the title requests CPU access inside the GPU-only twin at {base:p}+{size:#x}"
    );
    if !base.is_null() && !cpu_only_memory(asked, flags) {
        pengvin_gpu::um::cpu_only_gone(base as usize, size, "the title asks for GPU access in it");
    }
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    // A reservation of 64 KiB pages takes physical pages later (`XMemMapPhysicalPages`); on the host only a placeholder can.
    // shortcut: a later commit of part of it would fail (the title's 23 calls never do); replace that part of the placeholder then.
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            // Part of a placeholder the title split: it stays one, with the protection the title asked for it.
            split_part(base as usize, size, asked & 0x400 != 0, flags == GRAPHICS_HEAP);
            note_protection(asked, kind, flags, base as usize, size);
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let combined = asked & 0x400 != 0;
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    let backed = !placeholder
        && base.is_null()
        && kind & MEM_COMMIT != 0
        && kind & MEM_RESERVE_PLACEHOLDER == 0
        && protect == PAGE_READWRITE
        && size >= PAGE
        && size.is_multiple_of(4096);
    let reserved = kind & MEM_RESERVE_PLACEHOLDER != 0;
    let spanned = base.is_null() && (backed || reserved);
    // Spanned and aligned as the committed memory would be, but nothing is committed or backed.
    let backed = backed && !on_demand;
    if on_demand {
        kind &= !MEM_COMMIT;
    }
    let asked_size = size;
    let size = if spanned {
        size.next_multiple_of(pengvin_gpu::um::CELL)
    } else {
        size
    };
    if spanned {
        requirements.Alignment = pengvin_gpu::um::CELL;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
    }
    // SAFETY: the title's own arguments, cleaned of console bits; the
    // parameter points at `requirements`, which outlives the call.
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            base,
            size,
            kind,
            protect,
            if constrained {
                &mut parameter
            } else {
                std::ptr::null_mut()
            },
            constrained.into(),
        )
    };
    if at.is_null() {
        let error = std::io::Error::last_os_error();
        if kind & MEM_COMMIT != 0 {
            commit_refused(size, "virtual memory", error);
        } else {
            tracing::warn!(
                size,
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                %error,
                "XMemVirtualAlloc refused"
            );
        }
    }
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc"
        );
    }
    if !at.is_null() && spanned {
        pengvin_gpu::um::span(at as usize, size);
        }
    if !at.is_null() && backed {
        back(at as usize, asked_size.next_multiple_of(4096), combined);
    }
    if !at.is_null() && placeholder && combined {
        COMBINED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(at as usize, size);
    }
    if !at.is_null()
        && base.is_null()
        && reserved
        && kind & MEM_COMMIT == 0
        && cpu_only_memory(asked, flags)
    {
        let registered = pengvin_gpu::um::cpu_only(at as usize, size);
        tracing::info!(
            at = format_args!("{at:p}"),
            mb = size >> 20,
            protection = format_args!("{asked:#x}"),
            flags = format_args!("{flags:#x}"),
            registered,
            "title memory asked for without GPU access: page mappings there leave the card's page table alone"
        );
    }
    // The host chooses the address of the 24 GiB GPU twin.
    if !at.is_null()
        && constrained
        && reserved
        && kind & MEM_COMMIT == 0
        && asked == 0x801
        && flags == 0x3
        && asked_size == 24 << 30
    {
        pengvin_gpu::gpu_only::register(at as usize, size);
    }
    let size = asked_size;
    if !at.is_null() {
        pengvin_gpu::um::asked(at as usize, size, combined, is_graphics_heap_commit(kind, flags));
    }
    note_protection(asked, kind, flags, at as usize, size);
    at
}

static BACKED: Mutex<BTreeMap<usize, (usize, u32)>> = Mutex::new(BTreeMap::new());

/// Reservations for physical pages asked for write-combined: base and bytes.
static COMBINED: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

static PARTS: Mutex<BTreeMap<usize, u64>> = Mutex::new(BTreeMap::new());

fn split_part(at: usize, size: usize, combined: bool, heap: bool) {
    pengvin_gpu::um::asked(at, size, combined, heap);
    let mark = combined.then(|| pengvin_gpu::um::keep_on_card(at, size));
    tracing::debug!(
        at = format_args!("{at:#x}"),
        size,
        combined,
        on_card = mark.is_some(),
        "part of a split placeholder asked for"
    );
    let old = {
        let mut parts = PARTS.lock().unwrap_or_else(|e| e.into_inner());
        match mark {
            Some(id) => parts.insert(at, id),
            None => parts.remove(&at),
        }
    };
    if let Some(id) = old {
        pengvin_gpu::um::unkeep(id);
    }
}

fn forget_reservation(range: std::ops::Range<usize>) {
    pengvin_gpu::um::forget_asked(range.clone());
    COMBINED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extract_if(range.clone(), |_, _| true)
        .for_each(drop);
    let mut parts = PARTS.lock().unwrap_or_else(|e| e.into_inner());
    for (_, id) in parts.extract_if(range, |_, _| true) {
        pengvin_gpu::um::unkeep(id);
    }
}

fn combined_at(at: usize) -> bool {
    COMBINED.lock().unwrap_or_else(|e| e.into_inner())
        .range(..=at)
        .next_back()
        .is_some_and(|(&base, &size)| at - base < size)
}

fn back(at: usize, size: usize, combined: bool) {
    let Some((id, _)) = pengvin_gpu::um::pool(size as u64, combined, combined, pengvin_gpu::um::Origin::TitleCommitted) else {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            size,
            "unified memory: no pool for committed graphics memory; copies there as before"
        );
        pengvin_gpu::um::refuse();
        return;
    };
    pengvin_gpu::mapping_record::asked(
        pengvin_gpu::mapping_record::Kind::Committed,
        [pengvin_gpu::mapping_record::Range { to: at as u64, len: size as u64, source: pengvin_gpu::mapping_record::Source::Pool(id) }],
    );
    let shown = pengvin_gpu::um::alias(id, 0, size, at);
    if !shown {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            size,
            "unified memory: committed graphics memory not shown by the driver; copies there as before"
        );
        pengvin_gpu::um::pool_gone(id);
        pengvin_gpu::um::refuse();
        return;
    }
    BACKED.lock().unwrap_or_else(|e| e.into_inner()).insert(at, (size, id));
}

fn unback(at: usize) {
    let Some((size, id)) = BACKED.lock().unwrap_or_else(|e| e.into_inner()).remove(&at) else {
        return;
    };
    pengvin_gpu::mapping_record::asked(
        pengvin_gpu::mapping_record::Kind::Released,
        [pengvin_gpu::mapping_record::Range { to: at as u64, len: size as u64, source: pengvin_gpu::mapping_record::Source::Hidden }],
    );
    pengvin_gpu::um::unalias(at, size);
    pengvin_gpu::um::pool_gone(id);
}

/// The protection bits say how each processor reaches the memory (0x200 uncached, 0x400 write-combined, 0x800 and up the GPU's);
/// logged with diagnostics for the 1st, 2nd, 4th.. time of each, with how much so far.
fn note_protection(protect: u32, kind: u32, flags: u64, at: usize, size: usize) {
    pengvin_probe::emit!(Asked { address: at as u64, bytes: size as u64, protection: protect, kind, flags });
    if !cfg!(feature = "diagnostics") {
        return;
    }
    pengvin_gpu::footprint::note_range(at as u64, size as u64, &format!("XMem kind {kind:#x} flags {flags:#x} protection {protect:#x}"));
    type Seen = std::collections::HashMap<(u32, u32, u64), (u64, usize)>;
    static SEEN: pengvin_probe::Mutex<Option<Seen>> = pengvin_probe::Mutex::new(None);
    let (n, bytes) = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let e = seen
            .get_or_insert_with(Default::default)
            .entry((protect, kind, flags))
            .or_default();
        *e = (e.0 + 1, e.1 + size);
        *e
    };
    if n.is_power_of_two() {
        tracing::info!(
            "title memory asked for as protection {protect:#x}, kind {kind:#x}, flags {flags:#x}: {n} times, {} MB, last {at:#x}+{size:#x}",
            bytes >> 20
        );
    }
}

/// `MEMORY_BASIC_INFORMATION` (the console's first 0x30 bytes are the
/// same), then the XMem flags and tag.
#[repr(C)]
pub(crate) struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

// shortcut: every committed page reports graphics memory and no tag (the title's BVH builder, the only caller, wants graphics memory);
// remember the flags of `XMemVirtualAlloc` regions if a title tells CPU-only memory apart.
pub(crate) extern "win64" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: the title passes room for the whole structure; the host
    // fails on a null one.
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

// `XMemAlloc` attributes: alignment as log2 (5 bits at 24, 4 bytes and up
// from 2), then the memory type, then bit 33: a 32-bit address.
const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
/// Our block header, just below the pointer handed out: [`UNIFIED_BLOCK`] or [`SMALL_BLOCK`] with
/// the pool index and the block's class, then how far the pointer is into the block.
const HEADER: usize = 2 * size_of::<usize>();
const SMALL_BLOCK: usize = 1 << 62;
const SMALL_POOL_SHIFT: u32 = 8;
const SMALL_CLASS_MASK: usize = (1 << SMALL_POOL_SHIFT) - 1;
static SMALL: [Mutex<small::Pool>; 2] = [const { Mutex::new(small::Pool::new()) }; 2];

type AllocRoutine = extern "win64" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "win64" fn(*mut c_void, u64);

/// The routines the title's exe exports as `__XMemAllocationHooks__`: `XMemAlloc` and `XMemFree` call them for the title's own calls and its middleware's; the `…Default` exports do not.
fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                let at = pengvin_loader::proc_address(base, "__XMemAllocationHooks__", &|_, _| None).unwrap_or(0);
                tracing::info!(found = at != 0, "xmem allocation hooks");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    // SAFETY: the export is two routine pointers.
    unsafe { (at as *const [usize; 2]).read() }
}

pub(crate) extern "win64" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

pub(crate) extern "win64" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

/// As on the console, every block is title memory the card can read: small ones are carved out of window cells, the rest get their own.
pub(crate) extern "win64" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    let write_combined = matches!((attributes >> 29) & 0xf, 1 | 2 | 5 | 8 | 12);
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE | if write_combined { PAGE_WRITECOMBINE } else { 0 },
        );
    }
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    let Some(total) = size.checked_add(align) else {
        return std::ptr::null_mut();
    };
    let (user, header) = match small::class(size, total) {
        Some(class) => {
            let pool = usize::from(write_combined);
            let block = SMALL[pool]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(class, || {
                    let cell = allocate_unified(pengvin_gpu::um::CELL, write_combined);
                    (!cell.is_null()).then_some(cell as usize)
                });
            // A class is aligned to its own size, which is at least `align`.
            (
                block.map(|at| at + align),
                [SMALL_BLOCK | (pool << SMALL_POOL_SHIFT) | class as usize, align],
            )
        }
        None => {
            let block = allocate_unified(total, write_combined) as usize;
            // A cell is aligned for anything up to its own size; past that, round up in it.
            let user = (block != 0).then(|| (block + HEADER).next_multiple_of(align));
            (user, [UNIFIED_BLOCK, user.map_or(0, |user| user - block)])
        }
    };
    let Some(user) = user else {
        tracing::warn!(size, align, "XMemAllocDefault: no window memory");
        return std::ptr::null_mut();
    };
    // SAFETY: the block holds at least the header below `user` and `size` bytes from it.
    unsafe { ((user - HEADER) as *mut [usize; 2]).write(header) };
    user as *mut c_void
}

pub(crate) extern "win64" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    // A whole reservation of `XMemVirtualAlloc`'s: committed graphics memory with what the GPU side noted of it, which the title's `VirtualFree` drops first.
    if attributes & ALLOC_32BIT != 0 {
        title_virtual_free(address, 0, MEM_RELEASE);
        return;
    }
    let user = address as usize;
    let header = user.saturating_sub(HEADER);
    let mut words = [0; 2];
    if !user.is_multiple_of(HEADER)
        || !in_unified_window(header, HEADER)
        || pengvin_linux::mem::read_words(header, &mut words).is_err()
    {
        tracing::error!(address = format_args!("{user:#x}"), "XMemFreeDefault: invalid block address");
        return;
    }
    let [kind, offset] = words.map(|word| word as usize);
    let Some(block) = user.checked_sub(offset).filter(|&at| {
        (HEADER..=1 << 31).contains(&offset) && in_unified_window(at, offset)
            && (kind != UNIFIED_BLOCK || at.is_multiple_of(pengvin_gpu::um::CELL))
    }) else {
        tracing::error!(address = format_args!("{user:#x}"), offset, "XMemFreeDefault: invalid block offset");
        return;
    };
    if kind == UNIFIED_BLOCK {
        unback(block);
        pengvin_gpu::um::span_gone(block);
        release_natively(block);
        return;
    }
    // The pool index is stored in the header, so freeing with other cache-type bits returns the block to its own pool.
    let pool = (kind & !SMALL_BLOCK) >> SMALL_POOL_SHIFT;
    let class = (kind & SMALL_CLASS_MASK) as u32;
    // A header that is no small block's names no pool or no block that is out.
    let given = SMALL
        .get(pool)
        .filter(|_| kind & SMALL_BLOCK != 0)
        .ok_or(small::NotOut)
        .and_then(|pool| pool.lock().unwrap_or_else(|e| e.into_inner()).give(class, block));
    let Ok(emptied) = given else {
        tracing::error!(
            address = format_args!("{:#x}", address as usize),
            header = format_args!("{kind:#x} {offset:#x}"),
            "XMemFreeDefault: a free of no block that is out (freed before, or not ours) is refused"
        );
        return;
    };
    if let Some(cell) = emptied {
        unback(cell);
        pengvin_gpu::um::span_gone(cell);
        release_natively(cell);
    }
}

fn tell_small_blocks(when: &str) {
    static LAST: Mutex<Option<[small::Stats; 2]>> = Mutex::new(None);
    let wb = SMALL[0].lock().unwrap_or_else(|e| e.into_inner()).stats();
    let wc = SMALL[1].lock().unwrap_or_else(|e| e.into_inner()).stats();
    let now = [wb, wc];
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if when != pengvin_gpu::AT_DEVICE_LOSS && *last == Some(now) {
        return;
    }
    *last = Some(now);
    tracing::info!(
        when,
        allocs = wb.allocs + wc.allocs,
        frees = wb.frees + wc.frees,
        live = wb.live + wc.live,
        cells_taken = wb.cells_taken + wc.cells_taken,
        cells_returned = wb.cells_returned + wc.cells_returned,
        cells_live = wb.cells_live + wc.cells_live,
        wb_allocs = wb.allocs,
        wb_frees = wb.frees,
        wb_live = wb.live,
        wb_peak_live = wb.peak_live,
        wb_cells_taken = wb.cells_taken,
        wb_cells_returned = wb.cells_returned,
        wb_cells_live = wb.cells_live,
        wb_cells_peak = wb.cells_peak,
        wc_allocs = wc.allocs,
        wc_frees = wc.frees,
        wc_live = wc.live,
        wc_peak_live = wc.peak_live,
        wc_cells_taken = wc.cells_taken,
        wc_cells_returned = wc.cells_returned,
        wc_cells_live = wc.cells_live,
        wc_cells_peak = wc.cells_peak,
        "xmem small blocks"
    );
}

pub(crate) extern "win64" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

// Physical pages are 64 KiB slices of a pagefile-backed section per allocation; a mapping is a view of consecutive slices in place of a host placeholder.

const PAGE: usize = 64 << 10;

const UNIFIED_HANDLE: usize = pengvin_gpu::um::SECTIONS;

const UNIFIED_BLOCK: usize = usize::MAX;

struct Section {
    handle: HANDLE,
    um: u32,
    pages: usize,
    home: Mutex<Home>,
    /// The table's store of the pool, once [`Home::settled`]: it does not change after.
    store: std::sync::OnceLock<pengvin_linux::mem::Store>,
}

/// Where a section's pool lies: it may still move to the card until its pages are first mapped or written, since nothing holds an address of it before that.
struct Home {
    window: usize,
    settled: bool,
}

impl Section {
    fn allocate(pages: usize) -> Option<Arc<Self>> {
        let bytes = (pages * PAGE) as u64;
        let (id, window) = pengvin_gpu::um::pool(bytes, false, true, pengvin_gpu::um::Origin::TitlePages)?;
        Some(Arc::new(Self {
            handle: (UNIFIED_HANDLE | id as usize) as HANDLE,
            um: id,
            pages,
            home: Mutex::new(Home { window, settled: false }),
            store: std::sync::OnceLock::new(),
        }))
    }

    fn window(&self, index: usize, n: usize) -> Option<usize> {
        let mut home = self.home.lock().unwrap_or_else(|e| e.into_inner());
        home.settled = true;
        (index + n <= self.pages && home.window != 0).then(|| home.window + index * PAGE)
    }

    fn store(&self) -> Option<pengvin_linux::mem::Store> {
        if let Some(&store) = self.store.get() {
            return Some(store);
        }
        if !self.home.lock().unwrap_or_else(|e| e.into_inner()).settled {
            return None;
        }
        let store = pengvin_gpu::um::store_of(self.um)?;
        Some(*self.store.get_or_init(|| store))
    }

    fn shown(&self, from: usize, len: usize) -> Vec<std::ops::Range<usize>> {
        self.store()
            .and_then(|store| pengvin_linux::mem::showing(store, from as u64, len).ok())
            .unwrap_or_default()
    }

    fn settle(&self, at: usize) {
        let mut home = self.home.lock().unwrap_or_else(|e| e.into_inner());
        if std::mem::replace(&mut home.settled, true) {
            return;
        }
        if !combined_at(at) {
            return;
        }
        if let Some(window) = pengvin_gpu::um::pool_to_card(self.um) {
            home.window = window;
        }
    }
}

// SAFETY: a section handle may be used from any thread.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        pengvin_gpu::um::pool_gone(self.um);
    }
}

#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

/// What each mapped 64 KiB page of title memory shows, by address; keeps its section alive while mapped.
#[derive(Default)]
struct Physical {
    views: HashMap<usize, Slice>,
}

impl Physical {
    pub(crate) fn put(&mut self, at: usize, slice: Slice) -> Option<Slice> {
        self.views.insert(at, slice)
    }

    pub(crate) fn take(&mut self, at: usize) -> Option<Slice> {
        self.views.remove(&at)
    }
}

struct Pages {
    next_page: usize,
    pages: HashMap<usize, Slice>,
}

impl Slice {
    fn key(&self) -> (usize, usize) {
        (self.section.handle as usize, self.index)
    }
}

static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(Default::default);

fn physical() -> MutexGuard<'static, Physical> {
    PHYSICAL.lock().unwrap_or_else(|e| e.into_inner())
}


fn claimed(pages: impl IntoIterator<Item = usize>) -> pengvin_linux::mem::Claim {
    let mut pages: Vec<usize> = pages.into_iter().collect();
    pages.sort_unstable();
    pages.dedup();
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for page in pages {
        match ranges.last_mut() {
            Some(range) if range.end == page => range.end += PAGE,
            _ => ranges.push(page..page + PAGE),
        }
    }
    pengvin_linux::mem::claim(&ranges)
}

/// The title's pages, apart from the views: DirectStorage looks pages up at every request from 24 workers and must not wait on mapping calls.
/// Written only where the title allocates or frees pages. Taken after [`PHYSICAL`] where both are.
static PAGES: LazyLock<RwLock<Pages>> = LazyLock::new(|| {
    RwLock::new(Pages {
        // Page numbers are opaque to titles; 0 stays unused.
        next_page: 0x10_0000,
        pages: HashMap::new(),
    })
});

fn page_table() -> RwLockReadGuard<'static, Pages> {
    PAGES.read().unwrap_or_else(|e| e.into_inner())
}

fn page_table_mut() -> RwLockWriteGuard<'static, Pages> {
    PAGES.write().unwrap_or_else(|e| e.into_inner())
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub(crate) extern "win64" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    let stock = n.min(pengvin_loader::ultrawide::STOCK_POOL_PAGES);
    const STEP: usize = 16 * MIB / PAGE;
    let sizes = std::iter::once(stock).chain((stock..n).step_by(STEP).map(|i| (n - i).min(STEP)));
    let Some(sections) = sizes.map(Section::allocate).collect::<Option<Vec<_>>>() else {
        pengvin_gpu::um::refuse();
        tracing::warn!(
            mb = size >> 20,
            flags = format_args!("{flags:#x}"),
            "XMemAllocatePhysicalPages: the card driver could not back the pages"
        );
        put(count, 0);
        return 0;
    };
    tracing::info!(
        mb = size >> 20,
        flags = format_args!("{flags:#x}"),
        sections = sections.len(),
        "XMemAllocatePhysicalPages"
    );
    let mut table = page_table_mut();
    let first = table.next_page;
    for section in sections {
        for index in 0..section.pages {
            let number = table.next_page;
            table.next_page += FRAMES;
            table.pages.insert(number, Slice { section: section.clone(), index });
        }
    }
    // Title memory is touched without our locks: a fault there may wait for
    // a mapping call, which takes them.
    drop(table);
    for index in 0..n {
        // SAFETY: the title passes room for `n` page numbers.
        unsafe { pages.add(index).write(first + index * FRAMES) };
    }
    1
}

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of 16: the title keeps them as 21-bit `number >> 4` and rebuilds them with `<< 4`.
const FRAMES: usize = PAGE >> 12;

/// Pages still mapped stay readable through their views until unmapped.
pub(crate) extern "win64" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    // SAFETY: the title passes `n` page numbers.
    let numbers = unsafe { std::slice::from_raw_parts(pages, n) }.to_vec();
    let mut table = page_table_mut();
    // Dropped without the lock: the last page of a section unmaps its window.
    let gone: Vec<Slice> = numbers
        .iter()
        .filter_map(|number| table.pages.remove(number))
        .collect();
    drop(table);
    drop(gone);
    1
}

fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Slice, usize)>> {
    match runs_in(&page_table(), pages, offset, len)? {
        Ok(runs) => Some(runs),
        Err(page) => {
            tracing::warn!(
                page,
                offset,
                len,
                "a physical page the title does not own (any more)"
            );
            None
        }
    }
}

/// [`runs`] from a table the caller holds: `Err` with the first page the title no longer owns, `None` if the range does not fit the list.
fn runs_in(table: &Pages, pages: &[usize], offset: usize, len: usize) -> Option<Result<Vec<(Slice, usize)>, usize>> {
    let end = offset.checked_add(len)?;
    let pages = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    let mut runs: Vec<(Slice, usize)> = Vec::new();
    for page in pages {
        let Some(slice) = table.pages.get(page) else {
            return Some(Err(*page));
        };
        match runs.last_mut() {
            Some((first, n))
                if Arc::ptr_eq(&first.section, &slice.section)
                    && slice.index == first.index + *n =>
            {
                *n += 1;
            }
            _ => runs.push((slice.clone(), 1)),
        }
    }
    Some(Ok(runs))
}

pub(crate) fn pages_known(pages: &[usize], offset: usize, len: usize) -> bool {
    let table = page_table();
    pages
        .get(offset / PAGE..(offset + len).div_ceil(PAGE))
        .is_some_and(|pages| pages.iter().all(|page| table.pages.contains_key(page)))
}

/// A hold keeps the sections alive even if the title removes their page numbers or replaces their views.
pub(crate) struct PhysicalWrite {
    runs: Vec<(Slice, usize)>,
    offset: usize,
    len: usize,
}

impl PhysicalWrite {
    pub(crate) fn resolve(pages: &[usize], offset: usize, len: usize) -> Option<Self> {
        let runs = runs(pages, offset, len)?;
        Some(Self { runs, offset, len })
    }

    pub(crate) fn copy(&self, data: &[u8]) -> bool {
        if data.len() != self.len {
            return false;
        }
        let (mut within, mut done) = (self.offset % PAGE, 0);
        for (slice, n) in &self.runs {
            let k = (n * PAGE - within).min(data.len() - done);
            let Some(at) = slice.section.window(slice.index, *n) else {
                return false;
            };
            // SAFETY: the hold owns the pool's view. Other title uses race as on the console.
            unsafe {
                std::ptr::copy_nonoverlapping(data[done..].as_ptr(), (at + within) as *mut u8, k)
            };
            (within, done) = (0, done + k);
        }
        true
    }

    /// The bytes [`Self::copy`] writes, as (store, offset, bytes) runs of the sections it holds.
    pub(crate) fn stored(&self) -> Vec<(pengvin_linux::mem::Store, u64, u64)> {
        let (mut within, mut done) = (self.offset % PAGE, 0);
        let mut stored = Vec::new();
        for (slice, n) in &self.runs {
            let k = (n * PAGE - within).min(self.len - done);
            if let Some(store) = slice.section.store() {
                stored.push((store, (slice.index * PAGE + within) as u64, k as u64));
            }
            (within, done) = (0, done + k);
        }
        stored
    }
}

/// Physical pages over `window`, numbered apart from the title's and every other call's, for a
/// test that writes through them. Freed with [`XMemFreePhysicalPages`].
#[cfg(test)]
pub(crate) fn pages_over(window: &mut [u8], store: pengvin_linux::mem::Store) -> Vec<usize> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1 << 46);
    let n = window.len() / PAGE;
    let section = Arc::new(Section {
        handle: std::ptr::null_mut(),
        um: u32::MAX,
        pages: n,
        home: Mutex::new(Home {
            window: window.as_mut_ptr() as usize,
            settled: true,
        }),
        store: std::sync::OnceLock::from(store),
    });
    let first = NEXT.fetch_add(n * FRAMES, std::sync::atomic::Ordering::Relaxed);
    let mut table = page_table_mut();
    (0..n)
        .map(|index| {
            let number = first + index * FRAMES;
            let slice = Slice { section: section.clone(), index };
            table.pages.insert(number, slice);
            number
        })
        .collect()
}

/// The title addresses showing bytes `[offset, offset + len)` of `pages`, byte for byte (the title packs several small textures into one page and fills each with its own request),
/// as runs (address, bytes) in address order; empty if no view shows them.
pub(crate) fn shown_at(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let Some(end) = offset.checked_add(len) else {
        return Vec::new();
    };
    let first = offset / PAGE;
    let Some(touched) = pages.get(first..end.div_ceil(PAGE)) else {
        return Vec::new();
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        touched
            .iter()
            .map(|page| table.pages.get(page).cloned())
            .collect()
    };
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    for (i, slice) in slices.iter().enumerate() {
        let Some(slice) = slice else {
            continue;
        };
        let lo = if i == 0 { offset % PAGE } else { 0 };
        let hi = (end - (first + i) * PAGE).min(PAGE);
        let shown = slice.section.shown(slice.index * PAGE + lo, hi - lo);
        pieces.extend(shown.into_iter().map(|range| (range.start, range.len())));
    }
    pieces.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (at, bytes) in pieces {
        match runs.last_mut() {
            Some((start, n)) if *start + *n == at => *n += bytes,
            _ => runs.push((at, bytes)),
        }
    }
    runs
}

/// Windows `THREAD_PRIORITY_ABOVE_NORMAL` (1) and the corresponding Linux nice target (`-5`).
const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
const MAPPING_LIFT_NICE: i32 = -5;

/// The title's streaming thread runs below normal priority, as do sixteen workers of ours when pipelines are made; lifts it to above normal,
/// raising its Linux nice value first and only on success updating the Win32 priority; logs once on refusal.
pub(crate) fn lift_thread() {
    let tid = pengvin_linux::thread::tid();
    let below_normal_title = matches!(
        pengvin_linux::thread::info(tid).map(|i| i.class),
        Some(pengvin_linux::thread::Class::Title { priority }) if (-2..0).contains(&priority)
    );
    if !below_normal_title {
        return;
    }
    let (set, nice) = pengvin_linux::thread::raise_current(MAPPING_LIFT_NICE);
    if set {
        pengvin_win32::thread::SetThreadPriority(
            pengvin_win32::thread::GetCurrentThread(),
            THREAD_PRIORITY_ABOVE_NORMAL,
        );
        static LIFTED: std::sync::Once = std::sync::Once::new();
        LIFTED.call_once(|| {
            tracing::info!(
                nice,
                "mapping thread lifted above normal priority during XMemMapPhysicalPages"
            );
        });
    } else {
        static REFUSED: std::sync::Once = std::sync::Once::new();
        REFUSED.call_once(|| {
            tracing::info!(
                nice,
                rlimit_floor = ?pengvin_linux::thread::nice_floor(),
                "mapping thread lift above normal priority was refused by RLIMIT_NICE; continuing at current nice"
            );
        });
    }
}

pub(crate) extern "win64" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let base = address as usize;
    // Read before any lock is taken: a fault in title memory may wait for
    // the mapping call that holds them.
    // SAFETY: the title passes `n` page numbers, or null.
    let pages =
        (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) }.to_vec());
    if !base.is_multiple_of(PAGE) || n == 0 {
        tracing::warn!(
            address = format_args!("{base:#x}"),
            n,
            "XMemMapPhysicalPages: not whole pages"
        );
        return std::ptr::null_mut();
    }
    pengvin_gpu::mapping_record::asked(
        pengvin_gpu::mapping_record::Kind::Direct,
        (0..n).map(|i| pengvin_gpu::mapping_record::Range {
            to: (base + i * PAGE) as u64,
            len: PAGE as u64,
            source: match &pages {
                Some(numbers) => pengvin_gpu::mapping_record::Source::Pages(numbers[i] as u64),
                None => pengvin_gpu::mapping_record::Source::Hidden,
            },
        }),
    );
    let _claimed = claimed((0..n).map(|i| base + i * PAGE));
    let ops = match &pages {
        Some(numbers) => {
            let table = page_table();
            let ops = numbers
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    table
                        .pages
                        .get(p)
                        .cloned()
                        .map(|s| Op::new(base + i * PAGE, Some(s)))
                })
                .collect::<Option<Vec<_>>>();
            let Some(ops) = ops else {
                tracing::warn!("XMemMapPhysicalPages: unknown page");
                return std::ptr::null_mut();
            };
            ops
        }
        None => (0..n).map(|i| Op::new(base + i * PAGE, None)).collect(),
    };
    let applied = pengvin_gpu::um::defer_in_order(|| bind::apply(ops, pengvin_gpu::host_rt::Hider::Call));
    if !applied {
        return std::ptr::null_mut();
    }
    if let Some(numbers) = &pages {
        let mapped: Vec<(u64, u64)> = page_ids(numbers)
            .into_iter()
            .enumerate()
            .filter_map(|(i, id)| Some(((base + i * PAGE) as u64, id?)))
            .collect();
        pengvin_gpu::texture_pages_mapped(&mapped);
    }
    address
}

fn slice_id(slice: &Slice) -> u64 {
    let (section, index) = slice.key();
    (section as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ index as u64
}

/// An identity of each physical page that stays with it whatever address shows it.
pub(crate) fn page_ids(numbers: &[usize]) -> Vec<Option<u64>> {
    let table = page_table();
    numbers.iter().map(|n| table.pages.get(n).map(slice_id)).collect()
}

/// Null `pages`, or a page number 0 (the title passes 0 for addresses to clear), unmaps.
pub(crate) extern "win64" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    lift_thread();
    // Nothing to map; and the arrays need not be valid (even aligned) then.
    if n == 0 {
        return 1;
    }
    // SAFETY: the title passes `n` addresses.
    let addresses = unsafe { std::slice::from_raw_parts(addresses, n) }.to_vec();
    // SAFETY: the title passes `n` page numbers, or null.
    let pages =
        (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) }.to_vec());
    if n > 1 {
        let wanted: Vec<(usize, usize)> = addresses
            .iter()
            .enumerate()
            .map(|(i, &at)| (at as usize, pages.as_ref().map_or(0, |pages| pages[i])))
            .collect();
        if wanted.iter().all(|(at, _)| at % PAGE == 0) {
            let mut i = 0;
            while i < n {
                let (base, page) = wanted[i];
                let mut j = i + 1;
                while j < n
                    && wanted[j].0 == base + (j - i) * PAGE
                    && (wanted[j].1 == 0) == (page == 0)
                {
                    j += 1;
                }
                let numbers =
                    (page != 0).then(|| wanted[i..j].iter().map(|v| v.1).collect::<Vec<_>>());
                if XMemMapPhysicalPages(
                    base as *mut _,
                    j - i,
                    numbers.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                )
                .is_null()
                {
                    return 0;
                }
                i = j;
            }
            return 1;
        }
    }
    for (i, &address) in addresses.iter().enumerate() {
        let page = pages
            .as_ref()
            .map(|pages| &pages[i])
            .filter(|&&page| page != 0)
            .map_or(std::ptr::null(), std::ptr::from_ref);
        if XMemMapPhysicalPages(address, 1, page).is_null() {
            return 0;
        }
    }
    1
}

/// The GPU's page-mapping copies (`pengvin_gpu`, queue `CopyPageMappingsBatchX`): each range `(to, from, len)` shows at `to` the physical pages shown at `from` (`from` 0 unmaps).
/// Looked up now, done when what returns is called; false if a source page is not mapped physical memory.
pub(crate) fn plan_aliases(ranges: &[(u64, u64, u64)]) -> pengvin_gpu::resource::PagePlan {
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize)
                .step_by(PAGE)
                .map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    if pages
        .iter()
        .any(|p| p.0 % PAGE != 0 || p.1.is_some_and(|from| from % PAGE != 0))
    {
        tracing::warn!("a page-mapping copy of not whole pages");
        return pengvin_gpu::resource::PagePlan {
            apply: Box::new(|| false),
        };
    }
    let mut found = true;
    let planned: Vec<(usize, Option<Slice>)> = {
        let physical = physical();
        let mut given: HashMap<usize, Option<Slice>> = HashMap::new();
        pages
            .iter()
            .map(|&(to, from)| {
                let slice = from.and_then(|from| match given.get(&from) {
                    Some(slice) => slice.clone(),
                    None => physical.views.get(&from).cloned(),
                });
                found &= from.is_none() || slice.is_some();
                given.insert(to, slice.clone());
                (to, slice)
            })
            .collect()
    };
    let apply = Box::new(move || {
        lift_thread();
        let mut ok = found;
        let mut at = 0;
        while at < planned.len() {
            let mut ops: Vec<Op> = Vec::new();
            let mut touched = std::collections::HashSet::new();
            for (to, slice) in &planned[at..] {
                if !touched.insert(*to) {
                    break;
                }
                ops.push(Op::new(*to, slice.clone()));
                at += 1;
            }
            let _claimed = claimed(ops.iter().map(|op| op.at));
            ok &= bind::apply(ops, pengvin_gpu::host_rt::Hider::Copy);
        }
        let mapped: Vec<(u64, u64)> = planned
            .iter()
            .filter_map(|(to, slice)| Some((*to as u64, slice_id(slice.as_ref()?))))
            .collect();
        pengvin_gpu::texture_pages_mapped_later(&mapped);
        ok
    });
    pengvin_gpu::resource::PagePlan { apply }
}

struct Op {
    at: usize,
    slice: Option<Slice>,
}

impl Op {
    fn new(at: usize, slice: Option<Slice>) -> Op {
        Op { at, slice }
    }
}

fn commit_refused(len: usize, what: &str, error: std::io::Error) {
    tracing::warn!(len, %error, "committing {what} failed");
}

/// The oldest layout we know; newer titles pass other flag values (Minecraft
/// 0x20000001) and read the same leading fields.
#[repr(C)]
#[derive(Debug, Default)]
pub(crate) struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

#[derive(Clone, Copy)]
struct Used {
    anonymous: pengvin_linux::mem::Anonymous,
    pools: pengvin_gpu::um::TitlePools,
}

impl Used {
    /// The table and the pools are read one after the other, under two locks: a page that goes
    /// from one to the other in between is counted twice or not at all. Neither read makes a list.
    fn now() -> Used {
        Used {
            anonymous: pengvin_linux::mem::transact(|table| table.anonymous(0..usize::MAX)),
            pools: pengvin_gpu::um::title_pool_bytes(),
        }
    }

    /// What the title committed and its images, not [`ours`](pengvin_linux::mem::Anonymous::ours).
    fn anonymous(&self) -> usize {
        self.anonymous.title + self.anonymous.image
    }

    fn total(&self) -> usize {
        self.anonymous() + self.pools.total() as usize
    }
}

fn title_limit() -> usize {
    let (gpu_optimal, standard) = pengvin_gpu::console::current().title_memory();
    gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed)
}

static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// shortcut: all fields are filled whatever the flags ask for, and use is not split by bandwidth class (GPU-optimal use reads 0); track allocations per class if a title budgets from that field.
pub(crate) extern "win64" fn XMemGetWorkingSetStatistics(
    _which: u32,
    out: *mut WorkingSet,
) -> BOOL {
    pengvin_probe::tally!("memory: the title asks XMemGetWorkingSetStatistics", 1);
    if out.is_null() {
        return 0;
    }
    let used = Used::now();
    let stats = WorkingSet {
        title_limit: title_limit(),
        title_used: used.total(),
        gpu_optimal_limit: pengvin_gpu::console::current().title_memory().0,
        ..Default::default()
    };
    // Logged at the first asking, and with diagnostics every 1,024th: a title that budgets its streaming from these figures acts on them.
    let asked = if ASKED.load(Ordering::Relaxed) == 0 || cfg!(feature = "diagnostics") {
        ASKED.fetch_add(1, Ordering::Relaxed)
    } else {
        1
    };
    if asked.is_multiple_of(1024) {
        tracing::info!(
            asked = asked + 1,
            which = _which,
            limit_mb = stats.title_limit >> 20,
            used_mb = stats.title_used >> 20,
            anonymous_mb = used.anonymous() >> 20,
            pools_mb = used.pools.total() >> 20,
            "the title asks how much memory it uses"
        );
    }
    put(out, stats);
    1
}

fn tell_working_set(when: &str) {
    let asked = ASKED.load(Ordering::Relaxed);
    // No table walk on the path that reports a lost device: it may be lost inside a transaction.
    if asked == 0 || when == pengvin_gpu::AT_DEVICE_LOSS {
        return;
    }
    let started = std::time::Instant::now();
    let used = Used::now();
    let took = started.elapsed();
    tracing::info!(
        when,
        asked,
        limit_mb = title_limit() >> 20,
        used_mb = used.total() >> 20,
        title_commits_kb = used.anonymous.title >> 10,
        images_kb = used.anonymous.image >> 10,
        ours_left_out_kb = used.anonymous.ours >> 10,
        committed_pools_mb = used.pools.committed >> 20,
        page_pools_mb = used.pools.pages >> 20,
        resource_pools_mb = used.pools.resources >> 20,
        pages_owned_mb = (page_table().pages.len() * PAGE) >> 20,
        read_us = took.as_micros() as u64,
        "the title's working set, by part"
    );
}

pub(crate) fn tell(when: &str) {
    tell_working_set(when);
    tell_small_blocks(when);
}

/// Hands title memory (standard, in 2 MiB pages) to the system; a retail console has no tools memory for the other transfers.
pub(crate) extern "win64" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::info!(kind, size, "XMemTransferMemory");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = pengvin_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&t| t <= standard)
            })
            .is_ok();
    moved.into()
}

const NO_REGION: MEMORY_BASIC_INFORMATION = MEMORY_BASIC_INFORMATION {
    BaseAddress: std::ptr::null_mut(),
    AllocationBase: std::ptr::null_mut(),
    AllocationProtect: 0,
    PartitionId: 0,
    RegionSize: 0,
    State: 0,
    Protect: 0,
    Type: 0,
};

fn allocation_len(address: *const c_void) -> usize {
    if address.is_null() {
        return 0;
    }
    let process = GetCurrentProcess();
    let mut cur = address as usize;
    let mut total = 0usize;
    loop {
        let mut info = NO_REGION;
        // SAFETY: `info` points to valid stack storage of `MEMORY_BASIC_INFORMATION` size.
        let got = unsafe {
            VirtualQueryEx(
                process,
                cur as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0
            || info.State == MEM_FREE
            || !std::ptr::eq(info.AllocationBase, address)
            || info.RegionSize == 0
        {
            break;
        }
        let end = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if end <= cur {
            break;
        }
        total = end.saturating_sub(address as usize);
        cur = end;
    }
    total
}

/// What the GPU side noted of the memory goes first: the address may be other memory's the moment it is free.
extern "win64" fn title_virtual_free(address: *mut c_void, size: usize, kind: u32) -> BOOL {
    if kind != MEM_RELEASE {
        // SAFETY: the title's own arguments.
        return unsafe { VirtualFree(address, size, kind) };
    }
    if size != 0 {
        return 0;
    }
    pengvin_gpu::um::outside_block_gone(address as usize);
    pengvin_gpu::footprint::forget_range(address as u64);
    // First, while the reservation is still cpu_only's if it was: the card never saw
    // those pages, and must not be shown them on the way out.
    unmap_released(address as usize);
    let cpu_only = pengvin_gpu::um::cpu_only_touches(address as usize, 1);
    let gpu_only = pengvin_gpu::gpu_only::touches(address as usize, 1);
    if cpu_only || gpu_only {
        let released = allocation_len(address);
        if cpu_only {
            pengvin_gpu::um::cpu_only_released(address as usize, released);
        }
        if gpu_only {
            pengvin_gpu::gpu_only::release(address as usize, released);
        }
    }
    unback(address as usize);
    if let Some(len) = pengvin_gpu::um::span_gone(address as usize) {
        released_shown(address as usize, len);
    }
    release_natively(address as usize)
}

fn release_natively(at: usize) -> BOOL {
    use pengvin_linux::mem::{Refused, Released, transact};
    let result = transact(|table| {
        let held = table.reservation(at).ok_or(Refused::NotReserved)?;
        let released = table.release(at)?;
        forget_reservation(held.range);
        Ok(released)
    });
    match result {
        Ok(Released::Now) => 1,
        Err(Refused::Stores) => {
            tracing::error!(
                at = format_args!("{at:#x}"),
                "a reservation is released with pages of a store still mapped in it; refused, it stays reserved"
            );
            0
        }
        Err(_) => 0,
    }
}

/// Hides the physical pages still mapped in the reservation before the title releases it, through `bind::apply`: left mapped, the driver keeps its alias over addresses handed out again,
/// and its later drop of it maps `PROT_NONE` over whoever got them.
fn unmap_released(at: usize) {
    let Some(held) = pengvin_linux::mem::reservation(at).filter(|held| held.range.start == at)
    else {
        return;
    };
    let (start, end) = (held.range.start, held.range.end);
    let mut shown: Vec<usize> =
        physical().views.keys().copied().filter(|&view| view >= start && view < end).collect();
    if shown.is_empty() {
        return;
    }
    shown.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &view in &shown {
        match runs.last_mut() {
            Some((base, n)) if *base + *n * PAGE == view => *n += 1,
            _ => runs.push((view, 1)),
        }
    }
    let mut hidden = true;
    for &(base, n) in &runs {
        let ops = (0..n).map(|i| Op::new(base + i * PAGE, None)).collect();
        let _claimed = claimed((0..n).map(|i| base + i * PAGE));
        hidden &= pengvin_gpu::um::defer_in_order(|| bind::apply(ops, pengvin_gpu::host_rt::Hider::Release));
    }
    history::released_shown(start, end - start);
    static TIMES: AtomicU64 = AtomicU64::new(0);
    let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
    if times <= 16 || times.is_power_of_two() || !hidden {
        tracing::warn!(
            at = format_args!("{start:#x}"),
            mb = (end - start) >> 20,
            pages = shown.len(),
            hidden,
            times,
            "the title releases a reservation with physical pages still mapped in it; unmapped first"
        );
    }
}

fn released_shown(at: usize, len: usize) {
    let shown = physical()
        .views
        .keys()
        .filter(|&&view| view >= at && view - at < len)
        .count();
    if shown == 0 {
        return;
    }
    history::released_shown(at, len);
    static TIMES: AtomicU64 = AtomicU64::new(0);
    let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
    if times <= 16 || times.is_power_of_two() {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            mb = len >> 20,
            pages = shown,
            times,
            "the title releases a reservation with physical pages still mapped in it; they stay shown"
        );
    }
}

/// Null when the memory table refuses it or the host places it outside the window (not title memory the card can reach); the caller then falls back to the host's own allocation.
fn reserve_unified(size: usize, kind: u32, protect: u32) -> *mut c_void {
    let space = pengvin_gpu::um::SPACE;
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: (1usize << 32) as *mut c_void,
        HighestEndingAddress: (space.1 - 1) as *mut c_void,
        Alignment: pengvin_gpu::um::CELL,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let len = size.next_multiple_of(pengvin_gpu::um::CELL);
    // SAFETY: a fresh reservation at an address the host picks, so no Rust reference is under
    // it; the one parameter points at `requirements`, which outlives the call.
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null_mut(),
            len,
            kind,
            protect,
            &mut parameter,
            1,
        )
    };
    if at.is_null() || in_unified_window(at as usize, len) {
        return at;
    }
    tracing::error!(
        at = format_args!("{:#x}", at as usize),
        len = format_args!("{len:#x}"),
        window_end = format_args!("{:#x}", space.1),
        "the host placed a reservation for title memory outside the title's window, ignoring the address requirements it was given: refused"
    );
    // SAFETY: `at` is the reservation `VirtualAlloc2` just made; nothing has used it yet.
    unsafe { VirtualFree(at, 0, MEM_RELEASE) };
    std::ptr::null_mut()
}

fn in_unified_window(at: usize, len: usize) -> bool {
    let space = pengvin_gpu::um::SPACE;
    at >= space.0 && at.checked_add(len).is_some_and(|end| end <= space.1)
}

fn allocate_unified(size: usize, write_combined: bool) -> *mut c_void {
    let at = reserve_unified(size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if !at.is_null() {
        pengvin_gpu::um::span(at as usize, size.next_multiple_of(pengvin_gpu::um::CELL));
        pengvin_gpu::um::asked(at as usize, size, write_combined, false);
        back(at as usize, size.next_multiple_of(4096), write_combined);
    }
    at
}

/// Only a read-write commit is backed (through `allocate_unified`); a reservation, or a commit with no access or another type, is placed and noted as title memory, which keeps a retile's source inside the window.
fn place_in_window(
    size: usize,
    kind: u32,
    protect: u32,
) -> *mut c_void {
    let at = reserve_unified(size, kind, protect);
    if !at.is_null() {
        pengvin_gpu::um::span(at as usize, size.next_multiple_of(pengvin_gpu::um::CELL));
    }
    at
}

fn alloc_shape(
    address: *mut c_void,
    size: usize,
    kind: u32,
    protect: u32,
) -> pengvin_gpu::um::VirtualAllocShape {
    use pengvin_gpu::um::VirtualAllocShape as Shape;
    if !address.is_null() {
        return Shape::NamedAddress;
    }
    if kind & MEM_COMMIT == 0 {
        return if kind & MEM_RESERVE != 0 { Shape::ReserveOnly } else { Shape::OtherKind };
    }
    if protect != PAGE_READWRITE {
        return Shape::OtherProtection;
    }
    if size < PAGE {
        return Shape::CommitUnderPage;
    }
    if kind & !(MEM_COMMIT | MEM_RESERVE | 0x10_0000) != 0 {
        return Shape::OtherKind;
    }
    Shape::CommittedPage
}

extern "win64" fn title_virtual_alloc(
    address: *mut c_void,
    size: usize,
    kind: u32,
    protect: u32,
) -> *mut c_void {
    use pengvin_gpu::um::VirtualAllocShape;
    let shape = alloc_shape(address, size, kind, protect);
    pengvin_gpu::um::virtual_alloc_called(shape);
    if address.is_null() {
        let at = match shape {
            VirtualAllocShape::CommittedPage | VirtualAllocShape::CommitUnderPage => {
                allocate_unified(size, false)
            }
            VirtualAllocShape::ReserveOnly => {
                place_in_window(size, kind, protect)
            }
            VirtualAllocShape::OtherProtection | VirtualAllocShape::OtherKind => {
                place_in_window(size, kind, protect)
            }
            VirtualAllocShape::NamedAddress | VirtualAllocShape::WindowRefused => {
                std::ptr::null_mut()
            }
        };
        if !at.is_null() {
            return at;
        }
    }
    // SAFETY: the title's own arguments, as its `VirtualAlloc` on the console.
    let at = unsafe { VirtualAlloc(address, size, kind, protect) };
    pengvin_gpu::um::outside_block(
        at as usize,
        size,
        "VirtualAlloc, from the host",
        if shape == VirtualAllocShape::CommittedPage || shape == VirtualAllocShape::CommitUnderPage {
            VirtualAllocShape::WindowRefused
        } else {
            shape
        },
    );
    // Natively the memory table refuses what it does not support (guard pages, write watch,
    // large pages, ...) where Wine may not: say so, or the title only sees a null.
    if at.is_null() {
        static TIMES: AtomicU64 = AtomicU64::new(0);
        let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
        if times <= 16 || times.is_power_of_two() {
            tracing::warn!(
                address = format_args!("{address:p}"),
                size,
                kind = format_args!("{kind:#x}"),
                protect = format_args!("{protect:#x}"),
                times,
                "the title's VirtualAlloc refused by the native memory table"
            );
        }
    }
    at
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xmem",
        dlls: &[
            "xmem.dll",
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-memory-*",
        ],
        exports: vec![
            crate::HleExport {
                name: "VirtualFree",
                address: title_virtual_free as *const () as usize,
            },
            crate::HleExport {
                name: "VirtualAlloc",
                address: title_virtual_alloc as *const () as usize,
            },
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_win32::winmem::MEM_PRESERVE_PLACEHOLDER;

    #[test]
    fn a_unified_reservation_is_taken_only_inside_the_window() {
        let (start, end) = pengvin_gpu::um::SPACE;
        let cell = pengvin_gpu::um::CELL;
        assert!(in_unified_window(1 << 32, cell));
        assert!(in_unified_window(end - cell, cell));
        assert!(!in_unified_window(end - cell, 2 * cell));
        assert!(!in_unified_window(end, cell));
        assert!(!in_unified_window(0x20_1af8_1000, 0x1000));
        assert!(!in_unified_window(start - 0x1000, 0x1000));
        assert!(!in_unified_window(usize::MAX - 0xfff, 0x1000));
    }

    fn query(address: *const c_void) -> BasicInformation {
        let mut info = BasicInformation {
            host: NO_REGION,
            flags: 0,
            tag_code: 0,
            tag: [0; 4],
        };
        assert_eq!(XMemVirtualQuery(GetCurrentProcess(), address, &mut info), 1);
        info
    }

    #[test]
    fn freeing_a_32bit_block_drops_what_unified_memory_noted_of_it() {
        let p = XMemAllocDefault(PAGE, ALLOC_32BIT);
        assert!(!p.is_null() && (p as usize) < 1 << 32);
        BACKED.lock().unwrap().insert(p as usize, (PAGE, u32::MAX));
        XMemFreeDefault(p, ALLOC_32BIT);
        assert!(
            !BACKED.lock().unwrap().contains_key(&(p as usize)),
            "the record of a freed block stays"
        );
    }

    #[test]
    fn alloc_honours_alignment_and_frees() {
        for (field, align) in [(0, 16), (4, 16), (0xc, 4096), (0x10, 64 * 1024)] {
            let attributes = field << ALIGNMENT_SHIFT | 1 << 29;
            let p = XMemAlloc(100, attributes);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0, "field {field:#x}");
            // SAFETY: 100 bytes were allocated.
            unsafe { p.cast::<u8>().write_bytes(0xab, 100) };
            XMemFree(p, attributes);
        }
        let p = XMemAlloc(4096, ALLOC_32BIT);
        assert!(!p.is_null() && (p as usize) < 1 << 32);
        XMemFree(p, ALLOC_32BIT);
    }

    #[test]
    fn every_block_is_in_the_window() {
        let (window, end) = pengvin_gpu::um::SPACE;
        for (size, field) in [(0, 0), (0x100, 8), (PAGE - 1, 0x10), (PAGE, 4), (0x100, 23), (PAGE, 23)] {
            let attributes = field << ALIGNMENT_SHIFT;
            let align = 1usize << field.max(4);
            let p = XMemAllocDefault(size, attributes);
            let at = p as usize;
            assert!(at >= window && at + size <= end, "{size:#x} {field}: {at:#x}");
            assert_eq!(at % align, 0, "{size:#x} {field}: {at:#x}");
            // SAFETY: `size` bytes were allocated.
            unsafe { p.cast::<u8>().write_bytes(0xab, size) };
            XMemFreeDefault(p, attributes);
        }
    }

    #[test]
    fn small_free_returns_block_to_header_pool_ignoring_attributes() {
        let wc = 1u64 << 29;
        let wb = 0u64;
        let keep = XMemAllocDefault(0x500, wc);
        let p = XMemAllocDefault(0x500, wc);
        assert!(!keep.is_null() && !p.is_null());
        XMemFreeDefault(p, wb);
        let reused = XMemAllocDefault(0x500, wc);
        assert_eq!(reused, p, "freed write-combined block must return to the write-combined pool");
        XMemFreeDefault(reused, wc);
        XMemFreeDefault(keep, wc);
    }

    #[test]
    fn small_double_and_foreign_frees_are_refused() {
        let keep = XMemAllocDefault(0x1800, 0);
        let p = XMemAllocDefault(0x1800, 0);
        assert!(!keep.is_null() && !p.is_null());
        XMemFreeDefault(p, 0);
        XMemFreeDefault(p, 0);
        let (one, two) = (XMemAllocDefault(0x1800, 0), XMemAllocDefault(0x1800, 0));
        assert_ne!(one, two);
        for kind in [0, SMALL_BLOCK | (7 << SMALL_POOL_SHIFT)] {
            unsafe { keep.cast::<[usize; 2]>().write([kind, HEADER]) };
            XMemFreeDefault(keep.wrapping_byte_add(HEADER), 0);
        }
        for p in [one, two, keep] {
            XMemFreeDefault(p, 0);
        }
    }

    #[test]
    fn virtual_alloc_meets_console_constraints() {
        const GPU_READ_WRITE: u32 = 0x2000;
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            PAGES_2M | MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | 7 << 12,
            PAGE_READWRITE | GPU_READ_WRITE,
        );
        assert!(!p.is_null());
        assert_eq!(p as usize % (2 * MIB), 0);
        assert!((p as usize) < 1 << 40);
        let info = query(p);
        assert_eq!(info.host.State, MEM_COMMIT);
        assert_eq!(info.host.Protect, PAGE_READWRITE);
        assert_eq!(info.flags & GRAPHICS, GRAPHICS);
        assert_eq!(title_virtual_free(p, 0, MEM_RELEASE), 1);
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            16 << 30,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!p.is_null() && (p as usize) >= 1 << 32, "{p:p}");
        assert!((p as usize) + (16 << 30) <= 1 << 40, "{p:p}");
        assert_eq!(query(p).flags, 0);
        assert_eq!(title_virtual_free(p, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn transfers_shrink_the_title_budget() {
        let mut before = WorkingSet::default();
        assert_eq!(XMemGetWorkingSetStatistics(0x2000_0001, &mut before), 1);
        assert_eq!(XMemTransferMemory(0, 128 * MIB - 1), 1);
        assert_eq!(XMemTransferMemory(2, MIB), 0, "no tools memory");
        let standard = pengvin_gpu::console::current().title_memory().1;
        assert_eq!(XMemTransferMemory(0, standard), 0, "over budget");
        let mut after = WorkingSet::default();
        XMemGetWorkingSetStatistics(0x2000_0001, &mut after);
        assert_eq!(before.title_limit - after.title_limit, 128 * MIB);
    }

    #[test]
    fn statistics_have_the_console_layout() {
        assert_eq!(size_of::<WorkingSet>(), 0x50);
        assert_eq!(size_of::<BasicInformation>(), 0x40);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_limit), 0x28);
    }

    #[test]
    fn only_memory_without_any_gpu_access_is_cpu_only() {
        for (protect, flags) in [(0x4, 0x21), (0x4, 0x181)] {
            assert!(cpu_only_memory(protect, flags), "{protect:#x} {flags:#x}");
        }
        for (protect, flags) in [
            (0x801, 0x3),
            (0x22004, 0x183),
            (0x2404, 0x283),
            (0x42404, 0x283),
            (0x1, 0x7),
            (0x1004, 0x27),
            (0x1404, 0x27),
            (0x8404, 0x27),
            (0x2004, 0x23),
            (0x2404, 0x23),
            (0x2004, 0x283),
        ] {
            assert!(!cpu_only_memory(protect, flags), "{protect:#x} {flags:#x}");
        }
        assert!(!cpu_only_memory(0x4, 0x23));
        assert!(!cpu_only_memory(0x2004, 0x21));
        assert!(!cpu_only_memory(0x804, 0x21));
        assert!(cpu_only_memory(0x604, 0x21));
    }

    #[test]
    fn allocation_len_measures_reserved_and_partially_committed_regions() {
        let reserve_len = 256 * 1024;
        let commit_len = 64 * 1024;
        // SAFETY: reserves and frees private process virtual memory for this unit test.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), reserve_len, MEM_RESERVE, PAGE_NOACCESS);
            assert!(!base.is_null());
            assert_eq!(allocation_len(base), reserve_len);
            let committed = VirtualAlloc(base, commit_len, MEM_COMMIT, PAGE_READWRITE);
            assert_eq!(committed, base);
            assert_eq!(allocation_len(base), reserve_len);
            assert_ne!(VirtualFree(base, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn resolved_physical_destination_keeps_removed_backing_until_landing_ends() {
        let mut first = vec![0u8; PAGE];
        let mut second = vec![0u8; PAGE];
        let base = usize::MAX & !(FRAMES - 1);
        let mut holds = Vec::new();
        let mut sections = Vec::new();

        for (i, data) in [&mut first, &mut second].into_iter().enumerate() {
            let number = base - i * FRAMES;
            let section = Arc::new(Section {
                handle: std::ptr::null_mut(),
                um: u32::MAX,
                pages: 1,
                home: Mutex::new(Home {
                    window: data.as_mut_ptr() as usize,
                    settled: true,
                }),
                store: std::sync::OnceLock::new(),
            });
            sections.push(Arc::downgrade(&section));
            assert!(
                page_table_mut()
                    .pages
                    .insert(number, Slice { section, index: 0 })
                    .is_none()
            );
            let hold = PhysicalWrite::resolve(&[number], PAGE - 1, 1).unwrap();
            assert_eq!(XMemFreePhysicalPages(1, &number), 1);
            assert!(!pages_known(&[number], PAGE - 1, 1));
            assert!(hold.copy(&[i as u8 + 1]));
            holds.push(hold);
        }

        assert_eq!((first[PAGE - 1], second[PAGE - 1]), (1, 2));
        assert!(sections.iter().all(|section| section.strong_count() == 1));
        drop(holds);
        assert!(sections.iter().all(|section| section.strong_count() == 0));
    }

    #[test]
    fn physical_page_reservations_split_and_join_as_placeholders() {
        const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
        const GPU_READ_WRITE: u32 = 0x2000;
        let size = pengvin_gpu::um::CELL;
        let protect = PAGE_READWRITE | GPU_READ_WRITE;
        let p = XMemVirtualAlloc(std::ptr::null_mut(), size, PAGES_64K | MEM_RESERVE, GRAPHICS, protect);
        assert!(!p.is_null());
        let at = p as usize;
        let info = query(p).host;
        assert_eq!((info.State, info.AllocationBase, info.RegionSize), (MEM_RESERVE, p, size));
        let part = (at + MIB) as *mut c_void;
        assert_eq!(title_virtual_free(part, MIB, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 1);
        let asked = XMemVirtualAlloc(part, MIB, PAGES_64K | MEM_RESERVE | MEM_REPLACE_PLACEHOLDER, GRAPHICS, protect);
        assert_eq!(asked, part);
        let info = query(part).host;
        assert_eq!((info.State, info.AllocationBase, info.RegionSize), (MEM_RESERVE, part, MIB));
        assert_eq!(query(p).host.RegionSize, MIB);
        assert_eq!(title_virtual_free(p, size, MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS), 1);
        assert_eq!(query(part).host.AllocationBase, p);
        assert_eq!(query(p).host.RegionSize, size);
        assert_eq!(title_virtual_free(p, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn graphics_heap_commit_tracks_flags_0x27_on_commit_only() {
        assert!(is_graphics_heap_commit(MEM_COMMIT, 0x27));
        assert!(is_graphics_heap_commit(MEM_RESERVE | MEM_COMMIT, 0x27));
        assert!(!is_graphics_heap_commit(MEM_RESERVE, 0x27));
        assert!(!is_graphics_heap_commit(MEM_COMMIT, 0x7));
        assert!(!is_graphics_heap_commit(MEM_COMMIT, 0x23));

        let reserve = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_NOACCESS,
        );
        assert!(!reserve.is_null());
        let at = reserve as usize;
        assert!(
            !pengvin_gpu::um::asked_heap()
                .iter()
                .any(|&(s, e)| s == at as u64 && e == (at + 2 * PAGE) as u64)
        );
        let commit = XMemVirtualAlloc(
            reserve,
            PAGE,
            MEM_COMMIT,
            GRAPHICS_HEAP,
            0x1404,
        );
        assert_eq!(commit, reserve);
        assert!(
            pengvin_gpu::um::asked_heap()
                .iter()
                .any(|&(s, e)| s == at as u64 && e == (at + PAGE) as u64),
            "committed flags 0x27 range should be recorded in um::asked_heap()"
        );
        assert_eq!(title_virtual_free(reserve, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn placeholder_parts_asked_with_flags_0x27_are_graphics_heap() {
        let in_heap = |at: usize, len: usize| {
            pengvin_gpu::um::asked_heap()
                .iter()
                .any(|&(s, e)| s <= at as u64 && e >= (at + len) as u64)
        };
        let size = pengvin_gpu::um::CELL;
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_NOACCESS,
        );
        assert!(!p.is_null());
        let at = p as usize;
        assert!(!in_heap(at, size));
        let parts = [(MIB, GRAPHICS_HEAP, 0x1004), (2 * MIB, GRAPHICS_HEAP, 0x1404), (3 * MIB, 0x23, 0x1004)];
        for (offset, flags, protect) in parts {
            let part = (at + offset) as *mut c_void;
            assert_eq!(title_virtual_free(part, MIB / 2, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 1);
            let asked = XMemVirtualAlloc(part, MIB / 2, PAGES_64K | MEM_RESERVE | MEM_REPLACE_PLACEHOLDER, flags, protect);
            assert_eq!(asked, part);
        }
        assert!(in_heap(at + MIB, MIB / 2), "a write-back part asked with flags 0x27 is graphics heap");
        assert!(in_heap(at + 2 * MIB, MIB / 2), "a write-combined part asked with flags 0x27 is graphics heap");
        assert!(!in_heap(at + 3 * MIB, MIB / 2), "a part asked with flags 0x23 is not");
        assert!(!in_heap(at, MIB), "the unsplit rest of the placeholder is not");
        assert_eq!(title_virtual_free(p, size, MEM_RELEASE | 1), 1);
        assert_eq!(title_virtual_free(p, 0, MEM_RELEASE), 1);
    }
}
