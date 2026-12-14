
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]

use std::ffi::c_void;

use std::ops::Range;

use pengvin_linux::mem::{self, Access, Owner, PAGE, Place, Refused, State, Table};

use crate::watch;

pub const GRANULARITY: usize = 64 << 10;

pub(crate) const NOTE_PLACEHOLDER: u64 = 1;
pub(crate) const NOTE_FREE: u64 = 2;
pub(crate) const NOTE_WATCHED: u64 = 4;
const NOTE_ORIGIN_SHIFT: u32 = 8;

fn free_placeholder(note: u64) -> bool {
    note & (NOTE_PLACEHOLDER | NOTE_FREE) == NOTE_PLACEHOLDER | NOTE_FREE
}

pub fn access_of(page: PAGE_PROTECTION_FLAGS) -> Option<Access> {
    Some(match page {
        PAGE_NOACCESS => Access::None,
        PAGE_READONLY => Access::Read,
        PAGE_READWRITE => Access::ReadWrite,
        PAGE_EXECUTE_READ => Access::ReadExecute,
        PAGE_EXECUTE_READWRITE => Access::ReadWriteExecute,
        _ => return None,
    })
}

pub fn protection_of(access: Access) -> PAGE_PROTECTION_FLAGS {
    match access {
        Access::None => PAGE_NOACCESS,
        Access::Read => PAGE_READONLY,
        Access::ReadWrite => PAGE_READWRITE,
        Access::ReadExecute => PAGE_EXECUTE_READ,
        Access::ReadWriteExecute => PAGE_EXECUTE_READWRITE,
    }
}

pub(crate) fn set_errno(code: libc::c_int) {
    unsafe { *libc::__errno_location() = code };
}

fn taken<T>(result: Result<T, Refused>) -> Option<T> {
    result.map_err(|refused| set_errno(refused.errno())).ok()
}

fn whole_pages(at: usize, len: usize) -> Result<Range<usize>, Refused> {
    let end = at
        .checked_add(len)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
        .filter(|_| len > 0)
        .ok_or(Refused::Asked)?;
    Ok(at - at % PAGE..end)
}

fn reserve(place: Place, len: usize, align: usize, note: u64) -> Option<usize> {
    let len = len.checked_next_multiple_of(GRANULARITY).filter(|&len| len != 0);
    taken(len.ok_or(Refused::Asked).and_then(|len| {
        mem::transact(|table| table.reserve(place, len, align.max(GRANULARITY), Owner::Title, note))
    }))
}

fn commit(at: usize, len: usize, access: Access) -> bool {
    taken(mem::transact(|table| {
        let range = whole_pages(at, len)?;
        let reservation = table.reservation(range.start).ok_or(Refused::NotReserved)?;
        if range.end <= reservation.range.end
            && free_placeholder(reservation.shell)
            && table.over(range).iter().any(|row| !row.source.shown())
        {
            return Err(Refused::Shape);
        }
        table.commit(at, len, access)
    }))
    .is_some()
}

fn decommit(at: usize, len: usize) -> bool {
    taken(mem::transact(|table| {
        let reservation = table.reservation(at).ok_or(Refused::NotReserved)?;
        if free_placeholder(reservation.shell) {
            return Err(Refused::Shape);
        }
        table.decommit(at, len)
    }))
    .is_some()
}

fn placeholder_over(table: &Table, at: usize, len: usize) -> Result<(Range<usize>, u64), Refused> {
    let end = at.checked_add(len).filter(|_| len != 0).ok_or(Refused::Asked)?;
    let reservation = table.reservation(at).ok_or(Refused::NotReserved)?;
    if end > reservation.range.end {
        return Err(Refused::NotReserved);
    }
    if reservation.shell & NOTE_PLACEHOLDER == 0 {
        return Err(Refused::Shape);
    }
    Ok((reservation.range, reservation.shell))
}

fn preserve(at: usize, len: usize) -> bool {
    taken(mem::transact(|table| {
        if !at.is_multiple_of(GRANULARITY) || !len.is_multiple_of(GRANULARITY) {
            return Err(Refused::Asked);
        }
        let (held, note) = placeholder_over(table, at, len)?;
        let whole = held == (at..at + len);
        if note & NOTE_FREE != 0 {
            return if whole { Err(Refused::Shape) } else { table.split(at..at + len) };
        }
        if !whole {
            return Err(Refused::Shape);
        }
        let rows = table.over(held);
        if rows.iter().any(|row| row.source.shown()) {
            return Err(Refused::Stores);
        }
        if rows.iter().any(|row| row.state == State::Committed) {
            table.decommit(at, len)?;
        }
        table.mark(at, note | NOTE_FREE)
    }))
    .is_some()
}

fn coalesce(at: usize, len: usize) -> bool {
    taken(mem::transact(|table| {
        let end = at.checked_add(len).ok_or(Refused::Asked)?;
        let first = table.reservation(at).filter(|first| first.range.start == at);
        if !first.is_some_and(|first| free_placeholder(first.shell)) {
            return Err(Refused::Shape);
        }
        table.join(at..end)
    }))
    .is_some()
}

fn replace(at: usize, len: usize, committed: Option<Access>) -> bool {
    taken(mem::transact(|table| {
        let (held, note) = placeholder_over(table, at, len)?;
        if held != (at..at + len) || note & NOTE_FREE == 0 {
            return Err(Refused::Shape);
        }
        if table.over(held).iter().any(|row| row.state == State::Committed) {
            return Err(Refused::Shape);
        }
        if let Some(access) = committed {
            table.commit(at, len, access)?;
        }
        table.mark(at, note & !NOTE_FREE)
    }))
    .is_some()
}

fn release(base: usize) -> bool {
    taken(mem::release(base)).is_some()
}

pub type HANDLE = *mut c_void;
pub type BOOL = i32;
pub type VIRTUAL_ALLOCATION_TYPE = u32;
pub type VIRTUAL_FREE_TYPE = u32;
pub type PAGE_PROTECTION_FLAGS = u32;
pub type PAGE_TYPE = u32;
pub type UNMAP_VIEW_OF_FILE_FLAGS = u32;
pub type MEM_EXTENDED_PARAMETER_TYPE = i32;

pub const MEM_COMMIT: VIRTUAL_ALLOCATION_TYPE = 4096u32;
pub const MEM_RESERVE: VIRTUAL_ALLOCATION_TYPE = 8192u32;
pub const MEM_DECOMMIT: VIRTUAL_FREE_TYPE = 16384u32;
pub const MEM_RELEASE: VIRTUAL_FREE_TYPE = 32768u32;
pub const MEM_FREE: VIRTUAL_ALLOCATION_TYPE = 65536u32;
pub const MEM_PRIVATE: PAGE_TYPE = 131072u32;
pub const MEM_IMAGE: PAGE_TYPE = 16777216u32;
pub const MEM_RESERVE_PLACEHOLDER: VIRTUAL_ALLOCATION_TYPE = 262144u32;
pub const MEM_REPLACE_PLACEHOLDER: VIRTUAL_ALLOCATION_TYPE = 16384u32;
pub const MEM_PRESERVE_PLACEHOLDER: UNMAP_VIEW_OF_FILE_FLAGS = 2u32;
pub const MEM_COALESCE_PLACEHOLDERS: VIRTUAL_FREE_TYPE = 1u32;
pub const MEM_LARGE_PAGES: VIRTUAL_ALLOCATION_TYPE = 536870912u32;
pub const MEM_WRITE_WATCH: VIRTUAL_ALLOCATION_TYPE = 0x0020_0000;
pub const WRITE_WATCH_FLAG_RESET: u32 = 1;
pub const MEM_RESET: VIRTUAL_ALLOCATION_TYPE = 524288u32;
pub const MEM_RESET_UNDO: VIRTUAL_ALLOCATION_TYPE = 16777216u32;
pub const MEM_TOP_DOWN: VIRTUAL_ALLOCATION_TYPE = 1048576u32;
pub const PAGE_NOACCESS: PAGE_PROTECTION_FLAGS = 1u32;
pub const PAGE_READONLY: PAGE_PROTECTION_FLAGS = 2u32;
pub const PAGE_READWRITE: PAGE_PROTECTION_FLAGS = 4u32;
pub const PAGE_EXECUTE_READ: PAGE_PROTECTION_FLAGS = 32u32;
pub const PAGE_EXECUTE_READWRITE: PAGE_PROTECTION_FLAGS = 64u32;
pub const PAGE_WRITECOPY: PAGE_PROTECTION_FLAGS = 8u32;
pub const PAGE_EXECUTE_WRITECOPY: PAGE_PROTECTION_FLAGS = 128u32;
pub const PAGE_GUARD: PAGE_PROTECTION_FLAGS = 256u32;
pub const PAGE_NOCACHE: PAGE_PROTECTION_FLAGS = 512u32;
pub const PAGE_WRITECOMBINE: PAGE_PROTECTION_FLAGS = 1024u32;
pub const MemExtendedParameterAddressRequirements: MEM_EXTENDED_PARAMETER_TYPE = 1i32;

const USER_END: usize = 1 << 47;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MEMORY_BASIC_INFORMATION {
    pub BaseAddress: *mut c_void,
    pub AllocationBase: *mut c_void,
    pub AllocationProtect: PAGE_PROTECTION_FLAGS,
    pub PartitionId: u16,
    pub RegionSize: usize,
    pub State: VIRTUAL_ALLOCATION_TYPE,
    pub Protect: PAGE_PROTECTION_FLAGS,
    pub Type: PAGE_TYPE,
}
impl Default for MEMORY_BASIC_INFORMATION {
    fn default() -> Self {
        // SAFETY: integers and raw pointers; all zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MEM_ADDRESS_REQUIREMENTS {
    pub LowestStartingAddress: *mut c_void,
    pub HighestEndingAddress: *mut c_void,
    pub Alignment: usize,
}
impl Default for MEM_ADDRESS_REQUIREMENTS {
    fn default() -> Self {
        // SAFETY: integers and raw pointers; all zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MEM_EXTENDED_PARAMETER {
    pub Anonymous1: MEM_EXTENDED_PARAMETER_0,
    pub Anonymous2: MEM_EXTENDED_PARAMETER_1,
}
impl Default for MEM_EXTENDED_PARAMETER {
    fn default() -> Self {
        // SAFETY: integers and raw pointers; all zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MEM_EXTENDED_PARAMETER_0 {
    pub _bitfield: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union MEM_EXTENDED_PARAMETER_1 {
    pub ULong64: u64,
    pub Pointer: *mut c_void,
    pub Size: usize,
    pub Handle: HANDLE,
    pub ULong: u32,
}
impl Default for MEM_EXTENDED_PARAMETER_1 {
    fn default() -> Self {
        // SAFETY: integers and raw pointers; all zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

fn errno() -> libc::c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Runs a call with `errno` cleared; if it is `refused` and nothing in it set
/// `errno` (no failing system call, no more fitting code set on the way), sets
/// `EINVAL`, so a caller logging [`std::io::Error::last_os_error`] after a
/// refusal reads why, not a stale error.
fn explained<T>(refused: impl Fn(&T) -> bool, call: impl FnOnce() -> T) -> T {
    set_errno(0);
    let got = call();
    if refused(&got) && errno() == 0 {
        set_errno(libc::EINVAL);
    }
    got
}

/// # Safety
///
/// None needed; `unsafe` only to match `windows-sys`, whose callers wrap it
/// in `unsafe {}`.
pub unsafe fn GetCurrentProcess() -> HANDLE {
    usize::MAX as HANDLE
}

fn is_current(process: HANDLE) -> bool {
    process.is_null() || process as usize == usize::MAX
}

/// `PAGE_NOCACHE` and `PAGE_WRITECOMBINE` are dropped, as Wine does; `PAGE_GUARD` stays refused.
fn protection(page: PAGE_PROTECTION_FLAGS) -> Option<Access> {
    access_of(page & !(PAGE_NOCACHE | PAGE_WRITECOMBINE))
}

/// Both are no-ops: `MEM_RESET` only allows dropping contents, so keeping them is legal and
/// `MEM_RESET_UNDO` honestly succeeds; a range over the allocation's end fails (`ERROR_INVALID_ADDRESS`).
fn reset(at: usize, size: usize) -> *mut c_void {
    let page = at - at % PAGE;
    let inside = at
        .checked_add(size)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
        .zip(mem::reservation(at))
        .is_some_and(|(end, held)| end <= held.range.end);
    if inside {
        page as *mut c_void
    } else {
        std::ptr::null_mut()
    }
}

/// # Safety
///
/// `params` points to `count` readable parameters (or `count` is 0), and an
/// address-requirements parameter's `Pointer` to a readable
/// [`MEM_ADDRESS_REQUIREMENTS`].
unsafe fn placement(
    params: *const MEM_EXTENDED_PARAMETER,
    count: u32,
) -> Option<(Place, usize)> {
    if count == 0 {
        return Some((Place::Anywhere, GRANULARITY));
    }
    if params.is_null() {
        return None;
    }
    // SAFETY: the caller's promise.
    let params = unsafe { std::slice::from_raw_parts(params, count as usize) };
    let mut place = Place::Anywhere;
    let mut align = GRANULARITY;
    for param in params {
        let kind = (param.Anonymous1._bitfield & 0xff) as MEM_EXTENDED_PARAMETER_TYPE;
        if kind != MemExtendedParameterAddressRequirements || !matches!(place, Place::Anywhere) {
            return None;
        }
        // SAFETY: every field of the union is plain data of pointer size.
        let req = unsafe { param.Anonymous2.Pointer } as *const MEM_ADDRESS_REQUIREMENTS;
        if req.is_null() {
            return None;
        }
        // SAFETY: the caller's promise.
        let req = unsafe { *req };
        let lowest = req.LowestStartingAddress as usize;
        let highest = match req.HighestEndingAddress as usize {
            0 => USER_END,
            end => end.checked_add(1)?,
        };
        if lowest >= highest {
            return None;
        }
        place = Place::Within { lowest, highest };
        align = req.Alignment.max(GRANULARITY);
    }
    Some((place, align))
}

/// # Safety
///
/// `extendedparameters` points to `parametercount` readable parameters, and
/// committing or reserving over `baseaddress` must not pull memory from
/// under live Rust references.
pub unsafe fn VirtualAlloc2(
    process: HANDLE,
    baseaddress: *const c_void,
    size: usize,
    allocationtype: VIRTUAL_ALLOCATION_TYPE,
    pageprotection: u32,
    extendedparameters: *mut MEM_EXTENDED_PARAMETER,
    parametercount: u32,
) -> *mut c_void {
    explained(
        |got: &*mut c_void| got.is_null(),
        // SAFETY: the caller's promise.
        || unsafe {
            alloc2(
                process,
                baseaddress,
                size,
                allocationtype,
                pageprotection,
                extendedparameters,
                parametercount,
            )
        },
    )
}

/// # Safety
///
/// As [`VirtualAlloc2`].
unsafe fn alloc2(
    process: HANDLE,
    baseaddress: *const c_void,
    size: usize,
    allocationtype: VIRTUAL_ALLOCATION_TYPE,
    pageprotection: u32,
    extendedparameters: *mut MEM_EXTENDED_PARAMETER,
    parametercount: u32,
) -> *mut c_void {
    let null = std::ptr::null_mut();
    // Only a placement hint: where a reservation goes is the kernel's (or
    // the address requirements') choice here.
    let allocationtype = allocationtype & !MEM_TOP_DOWN;
    if allocationtype == MEM_RESET || allocationtype == MEM_RESET_UNDO {
        if !is_current(process) || baseaddress.is_null() || size == 0 || parametercount != 0 {
            return null;
        }
        return reset(baseaddress as usize, size);
    }
    let reserve = allocationtype & MEM_RESERVE != 0;
    let commit = allocationtype & MEM_COMMIT != 0;
    let placeholder = allocationtype & MEM_RESERVE_PLACEHOLDER != 0;
    let replace = allocationtype & MEM_REPLACE_PLACEHOLDER != 0;
    let watch = allocationtype & MEM_WRITE_WATCH != 0;
    if !is_current(process)
        || allocationtype
            & !(MEM_RESERVE
                | MEM_COMMIT
                | MEM_RESERVE_PLACEHOLDER
                | MEM_REPLACE_PLACEHOLDER
                | MEM_WRITE_WATCH)
            != 0
        || (watch && !reserve)
        // Write watch over placeholders: no caller asks; not modelled.
        || (watch && (placeholder || replace))
        || !(reserve || commit)
        || size == 0
        || size > USER_END
    {
        return null;
    }
    let Some(prot) = protection(pageprotection) else {
        return null;
    };
    let base = baseaddress as usize;
    if placeholder && (!reserve || commit || replace || pageprotection != PAGE_NOACCESS) {
        return null;
    }
    if replace {
        if !reserve || base == 0 || parametercount != 0 {
            return null;
        }
        return if self::replace(base, size, commit.then_some(prot)) {
            baseaddress as *mut c_void
        } else {
            null
        };
    }
    if base == 0 || reserve {
        let (place, align, len) = if base == 0 {
            // SAFETY: the caller's promise.
            match unsafe { placement(extendedparameters, parametercount) } {
                Some((place, align)) => (place, align, size),
                None => return null,
            }
        } else {
            if parametercount != 0 {
                return null;
            }
            let start = base - base % GRANULARITY;
            let Some(end) = base.checked_add(size) else {
                return null;
            };
            (Place::At(start), GRANULARITY, end - start)
        };
        let note = if placeholder {
            static ORIGINS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let origin = ORIGINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            NOTE_PLACEHOLDER | NOTE_FREE | origin << NOTE_ORIGIN_SHIFT
        } else if watch {
            NOTE_WATCHED
        } else {
            0
        };
        let Some(start) = self::reserve(place, len, align, note) else {
            return null;
        };
        if commit {
            let at = if base == 0 { start } else { base };
            if !self::commit(at, size, prot) {
                let why = errno();
                release(start);
                set_errno(why);
                return null;
            }
        }
        if watch && let Some(held) = mem::reservation(start) {
            watch::reserved(held.range.start, held.range.end);
        }
        return start as *mut c_void;
    }
    if parametercount != 0 || !self::commit(base, size, prot) {
        return null;
    }
    (base - base % PAGE) as *mut c_void
}

/// # Safety
///
/// As [`VirtualAlloc2`].
pub unsafe fn VirtualAlloc(
    lpaddress: *const c_void,
    dwsize: usize,
    flallocationtype: VIRTUAL_ALLOCATION_TYPE,
    flprotect: PAGE_PROTECTION_FLAGS,
) -> *mut c_void {
    // SAFETY: no extended parameters; the rest is the caller's promise.
    unsafe {
        VirtualAlloc2(
            std::ptr::null_mut(),
            lpaddress,
            dwsize,
            flallocationtype,
            flprotect,
            std::ptr::null_mut(),
            0,
        )
    }
}

/// # Safety
///
/// Nothing may still use the memory given back.
pub unsafe fn VirtualFree(
    lpaddress: *mut c_void,
    dwsize: usize,
    dwfreetype: VIRTUAL_FREE_TYPE,
) -> BOOL {
    const PRESERVE: VIRTUAL_FREE_TYPE = MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER;
    const COALESCE: VIRTUAL_FREE_TYPE = MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS;
    let at = lpaddress as usize;
    let ok = explained(
        |ok| !ok,
        || match dwfreetype {
            MEM_RELEASE => dwsize == 0 && release(at),
            MEM_DECOMMIT => {
                let len = if dwsize == 0 {
                    match mem::reservation(at) {
                        Some(held) => held.range.end - at,
                        None => return false,
                    }
                } else {
                    dwsize
                };
                decommit(at, len)
            }
            PRESERVE => dwsize != 0 && preserve(at, dwsize),
            COALESCE => dwsize != 0 && coalesce(at, dwsize),
            _ => false,
        },
    );
    ok as BOOL
}

/// # Safety
///
/// `lpfloldprotect` is writable, and no live Rust reference may rely on
/// the access taken away.
pub unsafe fn VirtualProtect(
    lpaddress: *const c_void,
    dwsize: usize,
    flnewprotect: PAGE_PROTECTION_FLAGS,
    lpfloldprotect: *mut PAGE_PROTECTION_FLAGS,
) -> BOOL {
    let old = explained(Option::is_none, || {
        if lpfloldprotect.is_null() {
            return None;
        }
        taken(mem::protect(lpaddress as usize, dwsize, protection(flnewprotect)?))
    });
    let Some(old) = old else {
        return 0;
    };
    // SAFETY: the caller's promise.
    unsafe { lpfloldprotect.write(protection_of(old)) };
    1
}

/// # Safety
///
/// `lpbuffer` is writable for `dwlength` bytes.
pub unsafe fn VirtualQuery(
    lpaddress: *const c_void,
    lpbuffer: *mut MEMORY_BASIC_INFORMATION,
    dwlength: usize,
) -> usize {
    let at = lpaddress as usize;
    if lpbuffer.is_null() || dwlength < size_of::<MEMORY_BASIC_INFORMATION>() || at >= USER_END {
        set_errno(libc::EINVAL);
        return 0;
    }
    let page = at - at % PAGE;
    let info = match mem::query(at) {
        Some(info) => MEMORY_BASIC_INFORMATION {
            BaseAddress: page as *mut c_void,
            AllocationBase: info.reservation.range.start as *mut c_void,
            // An image's is PAGE_EXECUTE_WRITECOPY whatever its sections have, as Wine reports.
            AllocationProtect: if info.reservation.owner != Owner::Title {
                PAGE_EXECUTE_WRITECOPY
            } else {
                PAGE_NOACCESS
            },
            RegionSize: info.run.end - page,
            State: match info.state {
                State::Committed => MEM_COMMIT,
                State::Reserved => MEM_RESERVE,
            },
            Protect: match info.state {
                State::Committed => protection_of(info.access),
                State::Reserved => 0,
            },
            Type: if info.reservation.owner != Owner::Title {
                MEM_IMAGE
            } else {
                MEM_PRIVATE
            },
            ..Default::default()
        },
        None => MEMORY_BASIC_INFORMATION {
            BaseAddress: page as *mut c_void,
            RegionSize: mem::next_reservation(at).map_or(USER_END, |next| next.min(USER_END))
                - page,
            State: MEM_FREE,
            Protect: PAGE_NOACCESS,
            ..Default::default()
        },
    };
    // SAFETY: the caller's promise; the length was checked above.
    unsafe { lpbuffer.write(info) };
    size_of::<MEMORY_BASIC_INFORMATION>()
}

/// # Safety
///
/// As [`VirtualQuery`].
pub unsafe fn VirtualQueryEx(
    hprocess: HANDLE,
    lpaddress: *const c_void,
    lpbuffer: *mut MEMORY_BASIC_INFORMATION,
    dwlength: usize,
) -> usize {
    if !is_current(hprocess) {
        set_errno(libc::EINVAL);
        return 0;
    }
    // SAFETY: the caller's promise.
    unsafe { VirtualQuery(lpaddress, lpbuffer, dwlength) }
}

const WATCH_FAILED: u32 = u32::MAX;

/// # Safety
///
/// `lpdwcount` and `lpdwgranularity` are writable, and `lpaddresses` has
/// room for `*lpdwcount` addresses.
pub unsafe fn GetWriteWatch(
    dwflags: u32,
    lpbaseaddress: *const c_void,
    dwregionsize: usize,
    lpaddresses: *mut *mut c_void,
    lpdwcount: *mut usize,
    lpdwgranularity: *mut u32,
) -> u32 {
    let listed = explained(Option::is_none, || {
        if dwflags & !WRITE_WATCH_FLAG_RESET != 0
            || lpdwcount.is_null()
            || lpdwgranularity.is_null()
        {
            return None;
        }
        // SAFETY: the caller's promise.
        let room = unsafe { lpdwcount.read() };
        if room > 0 && lpaddresses.is_null() {
            return None;
        }
        let reset = dwflags & WRITE_WATCH_FLAG_RESET != 0;
        watch::listed(lpbaseaddress as usize, dwregionsize, reset, room)
    });
    let Some(pages) = listed else {
        return WATCH_FAILED;
    };
    // SAFETY: the caller's promise; `listed` returns at most `room` pages.
    unsafe {
        for (i, &page) in pages.iter().enumerate() {
            lpaddresses.add(i).write(page as *mut c_void);
        }
        lpdwcount.write(pages.len());
        lpdwgranularity.write(PAGE as u32);
    }
    0
}

/// # Safety
///
/// None needed; `unsafe` only to match `windows-sys`.
pub unsafe fn ResetWriteWatch(lpbaseaddress: *const c_void, dwregionsize: usize) -> u32 {
    if explained(
        |ok| !ok,
        || watch::clear(lpbaseaddress as usize, dwregionsize),
    ) {
        0
    } else {
        WATCH_FAILED
    }
}

static LOCAL: pengvin_probe::Mutex<std::collections::BTreeSet<usize>> =
    pengvin_probe::Mutex::new(std::collections::BTreeSet::new());

pub fn local_alloc(bytes: usize, zeroed: bool) -> *mut c_void {
    // A zero-byte block is still a block (Windows hands one out).
    let bytes = bytes.max(1);
    // SAFETY: plain allocations.
    let p = unsafe {
        if zeroed {
            libc::calloc(1, bytes)
        } else {
            libc::malloc(bytes)
        }
    };
    if !p.is_null() {
        LOCAL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(p as usize);
    }
    p
}

fn local_free(p: *mut c_void) -> bool {
    let ours = LOCAL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(p as usize));
    if ours {
        // SAFETY: `malloc`/`calloc` memory, taken out of the set once.
        unsafe { libc::free(p) };
    }
    ours
}

pub mod exports {
    use super::*;

    const ERROR_INVALID_HANDLE: u32 = 6;
    const ERROR_BAD_LENGTH: u32 = 24;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    const ERROR_NOACCESS: u32 = 998;

    /// stays null. Anything else is not freed: it comes back, with
    /// `ERROR_INVALID_HANDLE` (Wine, `LocalFree`). Moveable handles are
    /// never handed out here, so there are none to free.
    /// # Safety
    ///
    /// Nothing may use the block after it is freed.
    pub unsafe extern "win64" fn LocalFree(hMem: *mut c_void) -> *mut c_void {
        if hMem.is_null() || local_free(hMem) {
            return std::ptr::null_mut();
        }
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        hMem
    }

    /// # Safety
    ///
    /// As [`LocalFree`].
    pub unsafe extern "win64" fn GlobalFree(hMem: *mut c_void) -> *mut c_void {
        // SAFETY: the caller's promise.
        unsafe { LocalFree(hMem) }
    }

    /// # Safety
    ///
    /// `lpBuffer` is writable for `dwLength` bytes.
    pub unsafe extern "win64" fn VirtualQueryEx(
        hProcess: HANDLE,
        lpAddress: *const c_void,
        lpBuffer: *mut MEMORY_BASIC_INFORMATION,
        dwLength: usize,
    ) -> usize {
        let error = if hProcess as usize != usize::MAX {
            ERROR_INVALID_HANDLE
        } else if dwLength < size_of::<MEMORY_BASIC_INFORMATION>() {
            ERROR_BAD_LENGTH
        } else if lpBuffer.is_null() {
            ERROR_NOACCESS
        } else if lpAddress as usize >= USER_END {
            ERROR_INVALID_PARAMETER
        } else {
            // SAFETY: the caller's promise; the checks above are
            // `VirtualQuery`'s refusals.
            return unsafe { VirtualQuery(lpAddress, lpBuffer, dwLength) };
        };
        crate::thread::set_last_error(error);
        0
    }
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "LocalFree" => exports::LocalFree as *const () as usize,
        "GlobalFree" => exports::GlobalFree as *const () as usize,
        "VirtualQueryEx" => exports::VirtualQueryEx as *const () as usize,
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn serial() -> pengvin_probe::MutexGuard<'static, ()> {
        static SERIAL: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn write_faults(at: usize) -> bool {
        let _forking = crate::forks::starting();
        match unsafe { libc::fork() } {
            0 => unsafe {
                std::ptr::write_volatile(at as *mut u8, 1);
                pengvin_linux::sys::exit_now(0)
            },
            child => {
                let mut status = 0;
                unsafe { libc::waitpid(child, &mut status, 0) };
                libc::WIFSIGNALED(status)
                    && matches!(libc::WTERMSIG(status), libc::SIGSEGV | libc::SIGBUS)
            }
        }
    }

    pub(crate) struct DriverPages {
        pub(crate) at: usize,
        base: usize,
    }

    impl DriverPages {
        pub(crate) const LEN: usize = 4 * PAGE;

        pub(crate) fn new() -> DriverPages {
            let base = alloc(
                0,
                GRANULARITY,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            );
            assert_ne!(base, 0);
            let at = base + 4 * PAGE;
            let flags = libc::MAP_DROPPABLE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
            let prot = libc::PROT_READ | libc::PROT_WRITE;
            // SAFETY: over our own committed pages, nothing refers into them.
            let got = unsafe { libc::mmap(at as *mut c_void, Self::LEN, prot, flags, -1, 0) };
            assert_eq!(got as usize, at);
            watched(base, GRANULARITY, WRITE_WATCH_FLAG_RESET, GRANULARITY / PAGE)
                .expect("GetWriteWatch");
            DriverPages { at, base }
        }

        pub(crate) fn listed(&self) -> Vec<usize> {
            watched(self.base, GRANULARITY, 0, GRANULARITY / PAGE)
                .expect("GetWriteWatch")
                .0
                .into_iter()
                .filter_map(|o| o.checked_sub(self.at - self.base))
                .collect()
        }
    }

    impl Drop for DriverPages {
        fn drop(&mut self) {
            assert_eq!(free(self.base, 0, MEM_RELEASE), 1);
        }
    }

    // Far above where the kernel places mappings, and a fresh slot per call: no other thread lands in it.
    fn quiet_range(len: usize) -> usize {
        static SLOT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let flags = libc::MAP_PRIVATE
            | libc::MAP_ANONYMOUS
            | libc::MAP_NORESERVE
            | libc::MAP_FIXED_NOREPLACE;
        for _ in 0..64 {
            let slot = SLOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let at = (1usize << 44) + slot * (1 << 36);
            // SAFETY: FIXED_NOREPLACE never maps over anything.
            let got = unsafe { libc::mmap(at as *mut c_void, len, libc::PROT_NONE, flags, -1, 0) };
            if got as usize == at {
                // SAFETY: the mapping just made.
                unsafe { libc::munmap(got, len) };
                return at;
            }
        }
        panic!("no free range of {len:#x} bytes");
    }

    fn query(at: usize) -> MEMORY_BASIC_INFORMATION {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a local buffer of the right size.
        let n = unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
        assert_eq!(n, size_of::<MEMORY_BASIC_INFORMATION>());
        info
    }

    fn alloc(at: usize, size: usize, kind: u32, prot: u32) -> usize {
        // SAFETY: fresh or test-owned memory only.
        unsafe { VirtualAlloc(at as *const c_void, size, kind, prot) as usize }
    }

    fn free(at: usize, size: usize, kind: u32) -> BOOL {
        // SAFETY: test-owned memory, no references into it.
        unsafe { VirtualFree(at as *mut c_void, size, kind) }
    }

    fn requirements(req: &mut MEM_ADDRESS_REQUIREMENTS) -> MEM_EXTENDED_PARAMETER {
        let mut param = MEM_EXTENDED_PARAMETER::default();
        param.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        param.Anonymous2.Pointer = req as *mut _ as *mut c_void;
        param
    }

    struct Hole {
        raw: usize,
        total: usize,
        at: usize,
        len: usize,
    }

    impl Hole {
        fn new(len: usize) -> Hole {
            let total = len + 3 * GRANULARITY;
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
            // SAFETY: a fresh inaccessible mapping.
            let raw =
                unsafe { libc::mmap(std::ptr::null_mut(), total, libc::PROT_NONE, flags, -1, 0) };
            assert_ne!(raw, libc::MAP_FAILED);
            let raw = raw as usize;
            let at = (raw + GRANULARITY).next_multiple_of(GRANULARITY);
            // SAFETY: the middle of our own mapping.
            assert_eq!(unsafe { libc::munmap(at as *mut c_void, len) }, 0);
            Hole {
                raw,
                total,
                at,
                len,
            }
        }
    }

    impl Drop for Hole {
        fn drop(&mut self) {
            let end = self.at + self.len;
            // SAFETY: the two sides, ours; not the hole, which others may
            // have mapped since.
            unsafe {
                libc::munmap(self.raw as *mut c_void, self.at - self.raw);
                libc::munmap(end as *mut c_void, self.raw + self.total - end);
            }
        }
    }

    #[test]
    fn layout_matches_windows_x64() {
        assert_eq!(size_of::<MEMORY_BASIC_INFORMATION>(), 48);
        assert_eq!(
            std::mem::offset_of!(MEMORY_BASIC_INFORMATION, PartitionId),
            20
        );
        assert_eq!(
            std::mem::offset_of!(MEMORY_BASIC_INFORMATION, RegionSize),
            24
        );
        assert_eq!(size_of::<MEM_EXTENDED_PARAMETER>(), 16);
        assert_eq!(size_of::<MEM_ADDRESS_REQUIREMENTS>(), 24);
    }

    #[test]
    fn reserve_commit_with_address_requirements_lands_in_range() {
        let _serial = serial();
        let align = 16 * GRANULARITY;
        let len = 4 * align;
        let at = quiet_range(len);
        let (lowest, highest) = (at + PAGE, at + len);
        let mut req = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: lowest as *mut c_void,
            HighestEndingAddress: (highest - 1) as *mut c_void,
            Alignment: align,
        };
        let mut param = requirements(&mut req);
        let size = 3 * PAGE;
        // SAFETY: one valid parameter pointing at `req`.
        let got = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                size,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
                &mut param,
                1,
            )
        } as usize;
        assert_ne!(got, 0);
        assert!(got >= lowest && got + size <= highest, "{got:#x}");
        assert!(got.is_multiple_of(align), "{got:#x}");
        // SAFETY: just committed read-write.
        unsafe { std::ptr::write_volatile((got + size - 1) as *mut u8, 9) };
        let info = query(got);
        assert_eq!(
            (info.State, info.Protect, info.RegionSize, info.Type),
            (MEM_COMMIT, PAGE_READWRITE, size, MEM_PRIVATE)
        );
        assert!(write_faults(got + size));
        assert_eq!(free(got, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn commit_only_inside_a_reservation() {
        let _serial = serial();
        let base = alloc(0, 4 * GRANULARITY, MEM_RESERVE, PAGE_NOACCESS);
        assert_ne!(base, 0);
        assert!(base.is_multiple_of(GRANULARITY));
        let info = query(base);
        assert_eq!(
            (
                info.State,
                info.Protect,
                info.RegionSize,
                info.AllocationBase as usize
            ),
            (MEM_RESERVE, 0, 4 * GRANULARITY, base)
        );
        assert!(write_faults(base + 5 * PAGE));
        let got = alloc(base + 5 * PAGE + 10, PAGE, MEM_COMMIT, PAGE_READWRITE);
        assert_eq!(got, base + 5 * PAGE);
        assert!(!write_faults(base + 5 * PAGE));
        let info = query(base + 5 * PAGE + 100);
        assert_eq!(
            (info.BaseAddress as usize, info.State, info.RegionSize),
            (base + 5 * PAGE, MEM_COMMIT, 2 * PAGE)
        );
        assert_eq!(query(base + 7 * PAGE).State, MEM_RESERVE);
        let end = base + 4 * GRANULARITY;
        assert_eq!(alloc(end - PAGE, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE), 0);
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
        let hole = Hole::new(GRANULARITY);
        assert_eq!(alloc(hole.raw, PAGE, MEM_COMMIT, PAGE_READWRITE), 0);
        assert!(write_faults(hole.raw));
    }

    #[test]
    fn reserve_at_a_given_base_rounds_down() {
        let _serial = serial();
        let window = quiet_range(2 * GRANULARITY);
        let got = alloc(
            window + 3 * PAGE,
            PAGE,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READONLY,
        );
        assert_eq!(got, window);
        assert_eq!(query(window).State, MEM_RESERVE);
        let info = query(window + 3 * PAGE);
        assert_eq!((info.State, info.Protect), (MEM_COMMIT, PAGE_READONLY));
        assert!(write_faults(window + 3 * PAGE));
        assert_eq!(free(window, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn free_regions_run_to_the_next_reservation() {
        let _serial = serial();
        let raw = quiet_range(3 * GRANULARITY);
        let next = raw + 2 * GRANULARITY;
        let flags = libc::MAP_PRIVATE
            | libc::MAP_ANONYMOUS
            | libc::MAP_NORESERVE
            | libc::MAP_FIXED_NOREPLACE;
        // SAFETY: FIXED_NOREPLACE never maps over anything.
        let got = unsafe {
            libc::mmap(raw as *mut c_void, next - raw, libc::PROT_NONE, flags, -1, 0)
        };
        assert_eq!(got as usize, raw);
        assert_eq!(alloc(next, GRANULARITY, MEM_RESERVE, PAGE_NOACCESS), next);
        let info = query(raw + PAGE + 5);
        assert_eq!(info.State, MEM_FREE);
        assert_eq!(info.Protect, PAGE_NOACCESS);
        assert!(info.AllocationBase.is_null());
        assert_eq!(info.BaseAddress as usize, raw + PAGE);
        assert_eq!(info.RegionSize, next - raw - PAGE);
        let top = query(USER_END - 1);
        assert_eq!((top.State, top.RegionSize), (MEM_FREE, PAGE));
        let mut buf = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a local buffer.
        unsafe {
            assert_eq!(VirtualQuery(USER_END as *const c_void, &mut buf, 48), 0);
            assert_eq!(VirtualQuery((raw + PAGE) as *const c_void, &mut buf, 47), 0);
        }
        assert_eq!(free(next, 0, MEM_RELEASE), 1);
        // SAFETY: our own raw mapping.
        unsafe { libc::munmap(raw as *mut c_void, next - raw) };
    }

    #[test]
    fn protect_reports_the_old_value_and_holds() {
        let _serial = serial();
        let base = alloc(0, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE);
        assert_ne!(base, 0);
        assert_eq!(query(base).State, MEM_COMMIT);
        let mut old = 0;
        // SAFETY: no references into the page.
        assert_eq!(
            unsafe { VirtualProtect(base as *const c_void, PAGE, PAGE_READONLY, &mut old) },
            1
        );
        assert_eq!(old, PAGE_READWRITE);
        assert!(write_faults(base));
        assert!(!write_faults(base + PAGE));
        assert_eq!(query(base).Protect, PAGE_READONLY);
        // SAFETY: as above.
        assert_eq!(
            unsafe { VirtualProtect(base as *const c_void, PAGE, PAGE_EXECUTE_READ, &mut old) },
            1
        );
        assert_eq!(old, PAGE_READONLY);
        let past = base + 2 * PAGE;
        // SAFETY: as above.
        unsafe {
            assert_eq!(
                VirtualProtect(past as *const c_void, PAGE, PAGE_READWRITE, &mut old),
                0
            );
            assert_eq!(
                VirtualProtect(base as *const c_void, PAGE, 0x104, &mut old),
                0
            );
            assert_eq!(
                VirtualProtect(
                    base as *const c_void,
                    PAGE,
                    PAGE_READWRITE,
                    std::ptr::null_mut()
                ),
                0
            );
        }
        assert_eq!(query(base).Protect, PAGE_EXECUTE_READ);
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn decommit_with_size_zero_runs_to_the_end_of_the_reservation() {
        let _serial = serial();
        let base = alloc(0, 2 * GRANULARITY, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert_ne!(base, 0);
        let mid = base + GRANULARITY + 3 * PAGE;
        assert_eq!(free(mid, 0, MEM_DECOMMIT), 1);
        let head = query(base);
        assert_eq!(
            (head.State, head.RegionSize),
            (MEM_COMMIT, GRANULARITY + 3 * PAGE)
        );
        let tail = query(mid);
        assert_eq!(
            (tail.State, tail.Protect, tail.RegionSize),
            (MEM_RESERVE, 0, GRANULARITY - 3 * PAGE)
        );
        assert!(write_faults(mid));
        assert_eq!(free(base + PAGE, PAGE, MEM_DECOMMIT), 1);
        assert_eq!(query(base).RegionSize, PAGE);
        assert_eq!(query(base + PAGE).State, MEM_RESERVE);
        assert_eq!(query(base + 2 * PAGE).State, MEM_COMMIT);
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
        assert_eq!(free(base, 0, MEM_DECOMMIT), 0);
    }

    #[test]
    fn release_needs_size_zero_and_the_base() {
        let _serial = serial();
        let base = alloc(0, GRANULARITY, MEM_RESERVE, PAGE_NOACCESS);
        assert_ne!(base, 0);
        assert_eq!(free(base, GRANULARITY, MEM_RELEASE), 0);
        assert_eq!(free(base + PAGE, 0, MEM_RELEASE), 0);
        assert_eq!(free(base, 0, MEM_RELEASE | MEM_DECOMMIT), 0);
        assert_eq!(free(base, 0, MEM_PRESERVE_PLACEHOLDER), 0);
        assert_eq!(query(base).State, MEM_RESERVE);
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
        assert_eq!(free(base, 0, MEM_RELEASE), 0);
    }

    const PRESERVE: u32 = MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER;
    const COALESCE: u32 = MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS;
    const PLACEHOLDER: u32 = MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    const REPLACE: u32 = MEM_RESERVE | MEM_REPLACE_PLACEHOLDER;

    fn region(at: usize) -> (usize, usize, usize, u32, u32) {
        let info = query(at);
        (
            info.AllocationBase as usize,
            info.BaseAddress as usize,
            info.RegionSize,
            info.State,
            info.Type,
        )
    }

    #[test]
    fn placeholders_split_replace_preserve_and_coalesce() {
        let _serial = serial();
        let k = GRANULARITY;
        let base = alloc(0, 6 * k, PLACEHOLDER, PAGE_NOACCESS);
        assert_ne!(base, 0);
        assert_eq!(region(base), (base, base, 6 * k, MEM_RESERVE, MEM_PRIVATE));
        assert_eq!(alloc(base, PAGE, MEM_COMMIT, PAGE_READWRITE), 0);
        assert_eq!(free(base, PAGE, MEM_DECOMMIT), 0);
        assert_eq!(free(base + k, 2 * k, PRESERVE), 1);
        let parts = [(base, k), (base + k, 2 * k), (base + 3 * k, 3 * k)];
        for (at, len) in parts {
            assert_eq!(region(at), (at, at, len, MEM_RESERVE, MEM_PRIVATE));
            assert_eq!(query(at + len - 1).AllocationBase as usize, at);
        }
        let mid = base + k;
        assert_eq!(alloc(mid, 2 * k, REPLACE | MEM_COMMIT, PAGE_READWRITE), mid);
        let info = query(mid);
        assert_eq!(
            (info.State, info.Protect, info.RegionSize),
            (MEM_COMMIT, PAGE_READWRITE, 2 * k)
        );
        let byte = (mid + k + 5) as *mut u8;
        // SAFETY: just committed read-write.
        unsafe { byte.write_volatile(42) };
        assert!(!write_faults(mid + 2 * k - 1));
        assert!(write_faults(base + k - 1));
        assert!(write_faults(base + 3 * k));
        assert_eq!(free(base, 6 * k, COALESCE), 0);
        assert_eq!(free(mid, 2 * k, PRESERVE), 1);
        assert_eq!(region(mid), (mid, mid, 2 * k, MEM_RESERVE, MEM_PRIVATE));
        assert!(write_faults(mid + k + 5));
        assert_eq!(alloc(mid, 2 * k, REPLACE | MEM_COMMIT, PAGE_READWRITE), mid);
        // SAFETY: committed read-write again.
        assert_eq!(unsafe { byte.read_volatile() }, 0);
        assert_eq!(free(mid, 2 * k, PRESERVE), 1);
        assert_eq!(free(base, 6 * k, COALESCE), 1);
        assert_eq!(region(base), (base, base, 6 * k, MEM_RESERVE, MEM_PRIVATE));
        assert_eq!(query(base + 6 * k - 1).AllocationBase as usize, base);
        assert_eq!(alloc(base, 6 * k, REPLACE, PAGE_READWRITE), base);
        assert_eq!(
            alloc(base + PAGE, PAGE, MEM_COMMIT, PAGE_READWRITE),
            base + PAGE
        );
        assert!(!write_faults(base + PAGE));
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
        assert_eq!(query(base).State, MEM_FREE);
    }

    #[test]
    fn placeholder_calls_windows_refuses_are_refused() {
        let _serial = serial();
        let k = GRANULARITY;
        for (kind, prot) in [
            (PLACEHOLDER | MEM_COMMIT, PAGE_NOACCESS),
            (PLACEHOLDER, PAGE_READWRITE),
            (MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS),
            (PLACEHOLDER | MEM_REPLACE_PLACEHOLDER, PAGE_NOACCESS),
        ] {
            assert_eq!(alloc(0, k, kind, prot), 0, "{kind:#x} {prot:#x}");
        }
        let base = alloc(0, 4 * k, PLACEHOLDER, PAGE_NOACCESS);
        assert_ne!(base, 0);
        assert_eq!(free(base, 4 * k, PRESERVE), 0);
        assert_eq!(free(base + k, 0, PRESERVE), 0);
        assert_eq!(free(base + PAGE, k, PRESERVE), 0);
        assert_eq!(free(base + 3 * k, 2 * k, PRESERVE), 0);
        assert_eq!(free(base, 4 * k, COALESCE), 0);
        assert_eq!(free(base + k, k, PRESERVE), 1);
        assert_eq!(free(base + k, 2 * k, PRESERVE), 0);
        assert_eq!(alloc(base + k, 2 * k, REPLACE, PAGE_READWRITE), 0);
        assert_eq!(alloc(base + 2 * k, k, REPLACE, PAGE_READWRITE), 0);
        assert_eq!(alloc(base + 2 * k + PAGE, k, REPLACE, PAGE_READWRITE), 0);
        assert_eq!(
            alloc(
                base + k,
                k,
                MEM_REPLACE_PLACEHOLDER | MEM_COMMIT,
                PAGE_READWRITE
            ),
            0
        );
        assert_eq!(free(base, 3 * k, COALESCE), 0);
        assert_eq!(free(base + PAGE, 4 * k - PAGE, COALESCE), 0);
        assert_eq!(free(base, 5 * k, COALESCE), 0);
        for (at, len) in [(base, k), (base + k, k), (base + 2 * k, 2 * k)] {
            assert_eq!(region(at), (at, at, len, MEM_RESERVE, MEM_PRIVATE));
        }
        let plain = alloc(0, 2 * k, MEM_RESERVE, PAGE_NOACCESS);
        assert_ne!(plain, 0);
        assert_eq!(free(plain, k, PRESERVE), 0);
        assert_eq!(free(plain, 2 * k, PRESERVE), 0);
        assert_eq!(alloc(plain, 2 * k, REPLACE, PAGE_READWRITE), 0);
        assert_eq!(free(plain, 0, MEM_RELEASE), 1);
        assert_eq!(
            alloc(base + 2 * k, 2 * k, REPLACE, PAGE_READWRITE),
            base + 2 * k
        );
        assert_eq!(free(base + 2 * k, k, PRESERVE), 0);
        assert_eq!(free(base + 2 * k, 2 * k, PRESERVE), 1);
        assert_eq!(free(base, 4 * k, COALESCE), 1);
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn placeholders_of_different_reservations_do_not_coalesce() {
        let _serial = serial();
        let k = GRANULARITY;
        let at = quiet_range(4 * k);
        assert_eq!(alloc(at, 2 * k, PLACEHOLDER, PAGE_NOACCESS), at);
        assert_eq!(alloc(at + 2 * k, 2 * k, PLACEHOLDER, PAGE_NOACCESS), at + 2 * k);
        assert_eq!(free(at, 4 * k, COALESCE), 0);
        assert_eq!(free(at + k, 2 * k, PRESERVE), 0);
        assert_eq!(free(at + 3 * k, k, PRESERVE), 1);
        assert_eq!(free(at + 2 * k, 2 * k, COALESCE), 1);
        assert_eq!(region(at), (at, at, 2 * k, MEM_RESERVE, MEM_PRIVATE));
        assert_eq!(
            region(at + 2 * k),
            (at + 2 * k, at + 2 * k, 2 * k, MEM_RESERVE, MEM_PRIVATE)
        );
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
        assert_eq!(free(at + 2 * k, 0, MEM_RELEASE), 1);
    }

    fn watched(at: usize, len: usize, flags: u32, room: usize) -> Option<(Vec<usize>, u32)> {
        let mut pages = vec![std::ptr::null_mut(); room];
        let (mut count, mut granularity) = (room, 0);
        // SAFETY: room for `room` addresses, and writable counters.
        let failed = unsafe {
            GetWriteWatch(
                flags,
                at as *const c_void,
                len,
                pages.as_mut_ptr(),
                &mut count,
                &mut granularity,
            )
        };
        (failed == 0).then(|| {
            let offsets = pages[..count]
                .iter()
                .map(|&p| (p as usize).wrapping_sub(at))
                .collect();
            (offsets, granularity)
        })
    }

    fn listed(at: usize, len: usize) -> Vec<usize> {
        watched(at, len, 0, len / PAGE).expect("GetWriteWatch").0
    }

    fn poke(at: usize, offsets: &[usize]) {
        for &o in offsets {
            // SAFETY: test-owned committed read-write memory.
            unsafe { std::ptr::write_volatile((at + o) as *mut u8, 3) };
        }
    }

    fn reset_watch(at: usize, len: usize) -> u32 {
        // SAFETY: no memory is touched.
        unsafe { ResetWriteWatch(at as *const c_void, len) }
    }

    #[test]
    fn write_watch_lists_exactly_the_pages_written_a_page_at_a_time() {
        let _serial = serial();
        let len = 4 * GRANULARITY;
        let at = alloc(
            0,
            len,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
        );
        assert_ne!(at, 0);
        assert_eq!(
            watched(at, len, 0, len / PAGE),
            Some((vec![], PAGE as u32)),
            "fresh pages listed"
        );
        let offsets = [0, 3 * PAGE + 5, GRANULARITY + PAGE, len - 1];
        poke(at, &offsets);
        let expected: Vec<usize> = offsets.iter().map(|o| o / PAGE * PAGE).collect();
        assert_eq!(listed(at, len), expected);
        let from = at + 3 * PAGE + 9;
        let (part, _) = watched(from, GRANULARITY, 0, 64).unwrap();
        let part: Vec<usize> = part.iter().map(|o| from.wrapping_add(*o) - at).collect();
        assert_eq!(part, [3 * PAGE, GRANULARITY + PAGE]);
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn the_reset_flag_and_reset_write_watch_clear_and_later_writes_are_seen_again() {
        let _serial = serial();
        let len = GRANULARITY;
        let at = alloc(
            0,
            len,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
        );
        poke(at, &[PAGE, 7 * PAGE]);
        let (first, _) = watched(at, len, WRITE_WATCH_FLAG_RESET, 16).unwrap();
        assert_eq!(first, [PAGE, 7 * PAGE]);
        assert_eq!(
            listed(at, len),
            [0usize; 0],
            "the reset flag left pages listed"
        );
        poke(at, &[7 * PAGE]);
        assert_eq!(
            listed(at, len),
            [7 * PAGE],
            "a write after the reset was missed"
        );
        assert_eq!(listed(at, len), [7 * PAGE], "a read without the flag reset");
        assert_eq!(reset_watch(at, len), 0);
        assert_eq!(listed(at, len), [0usize; 0]);
        let mut old = 0;
        // SAFETY: no references into the pages.
        unsafe {
            assert_eq!(
                VirtualProtect(at as *const c_void, len, PAGE_READONLY, &mut old),
                1
            );
            assert_eq!(
                VirtualProtect(at as *const c_void, len, PAGE_READWRITE, &mut old),
                1
            );
        }
        poke(at, &[2 * PAGE]);
        assert_eq!(listed(at, len), [2 * PAGE]);
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn a_full_array_lists_the_first_pages_and_keeps_the_rest_for_the_next_call() {
        let _serial = serial();
        let len = GRANULARITY;
        let at = alloc(
            0,
            len,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
        );
        poke(at, &[0, 2 * PAGE, 5 * PAGE, 9 * PAGE]);
        let (first, _) = watched(at, len, WRITE_WATCH_FLAG_RESET, 2).unwrap();
        assert_eq!(first, [0, 2 * PAGE]);
        let (rest, _) = watched(at, len, WRITE_WATCH_FLAG_RESET, 2).unwrap();
        assert_eq!(
            rest,
            [5 * PAGE, 9 * PAGE],
            "pages past a full array were lost"
        );
        assert_eq!(listed(at, len), [0usize; 0]);
        poke(at, &[4 * PAGE]);
        assert_eq!(
            watched(at, len, WRITE_WATCH_FLAG_RESET, 0),
            Some((vec![], PAGE as u32))
        );
        assert_eq!(listed(at, len), [4 * PAGE]);
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn pages_committed_later_are_watched_and_decommitted_ones_are_not_listed() {
        let _serial = serial();
        let len = 2 * GRANULARITY;
        let at = alloc(0, len, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_NOACCESS);
        assert_ne!(at, 0);
        assert_eq!(listed(at, len), [0usize; 0], "reserved pages listed");
        let part = at + GRANULARITY;
        assert_eq!(alloc(part, 4 * PAGE, MEM_COMMIT, PAGE_READWRITE), part);
        let fresh: Vec<usize> = (0..4).map(|p| GRANULARITY + p * PAGE).collect();
        assert_eq!(listed(at, len), fresh);
        assert_eq!(reset_watch(at, len), 0);
        poke(part, &[2 * PAGE + 1]);
        assert_eq!(listed(at, len), [GRANULARITY + 2 * PAGE]);
        assert_eq!(free(part, 4 * PAGE, MEM_DECOMMIT), 1);
        assert_eq!(listed(at, len), [0usize; 0], "decommitted pages listed");
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn the_card_driver_s_pages_are_listed_once_written_and_not_before() {
        let _serial = serial();
        let len = GRANULARITY;
        let at = alloc(
            0,
            len,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
        );
        let over = at + 4 * PAGE;
        let flags = libc::MAP_DROPPABLE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: over our own committed pages, nothing refers into them.
        let got = unsafe { libc::mmap(over as *mut c_void, 3 * PAGE, prot, flags, -1, 0) };
        assert_eq!(got as usize, over);
        poke(at, &[PAGE]);
        assert_eq!(
            listed(at, len),
            [PAGE, 4 * PAGE, 5 * PAGE, 6 * PAGE],
            "the driver's fresh pages do not read as written"
        );
        assert_eq!(reset_watch(at, len), 0);
        assert_eq!(
            listed(at, len),
            [0usize; 0],
            "the driver's pages are listed after a reset with nothing written"
        );
        poke(at, &[5 * PAGE + 9]);
        assert_eq!(listed(at, len), [5 * PAGE], "a write to a driver page");
        // SAFETY: committed read-write memory of the test.
        assert_eq!(unsafe { std::ptr::read_volatile((at + 5 * PAGE + 9) as *const u8) }, 3);
        poke(at, &[PAGE, 4 * PAGE, 8 * PAGE]);
        let (first, _) = watched(at, len, WRITE_WATCH_FLAG_RESET, 3).unwrap();
        assert_eq!(first, [PAGE, 4 * PAGE, 5 * PAGE]);
        assert_eq!(listed(at, len), [8 * PAGE], "a write was lost");
        assert_eq!(reset_watch(at, len), 0);
        poke(at, &[4 * PAGE, 6 * PAGE]);
        assert_eq!(listed(at, len), [4 * PAGE, 6 * PAGE], "writes after the second reset");
        let mut old = 0;
        assert_eq!(reset_watch(at, len), 0);
        // SAFETY: no references into the pages.
        unsafe {
            assert_eq!(
                VirtualProtect(over as *const c_void, 3 * PAGE, PAGE_READONLY, &mut old),
                1
            );
            assert_eq!(
                VirtualProtect(over as *const c_void, 3 * PAGE, PAGE_READWRITE, &mut old),
                1
            );
        }
        assert_eq!(listed(at, len), [0usize; 0], "a protection change was taken for a write");
        poke(at, &[6 * PAGE]);
        assert_eq!(listed(at, len), [6 * PAGE]);
        mem::decommit(over, 3 * PAGE).unwrap();
        assert_eq!(listed(at, len), [0usize; 0]);
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn write_watch_is_refused_where_windows_refuses_it() {
        let _serial = serial();
        let plain = alloc(0, GRANULARITY, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        // Reallocated at the same address below, which only a quiet range keeps free.
        let at = alloc(
            quiet_range(GRANULARITY),
            GRANULARITY,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
        );
        assert!(plain != 0 && at != 0);
        assert_eq!(watched(plain, PAGE, 0, 4), None);
        assert_eq!(reset_watch(plain, PAGE), WATCH_FAILED);
        assert_eq!(watched(at, GRANULARITY + PAGE, 0, 4), None);
        assert_eq!(watched(at, 0, 0, 4), None);
        assert_eq!(watched(at, PAGE, 2, 4), None);
        let mut granularity = 0;
        let mut count = 4;
        // SAFETY: refused before anything is written.
        unsafe {
            let null = std::ptr::null_mut();
            let base = at as *const c_void;
            let no_count = std::ptr::null_mut();
            assert_eq!(
                GetWriteWatch(0, base, PAGE, null, no_count, &mut granularity),
                WATCH_FAILED
            );
            assert_eq!(
                GetWriteWatch(0, base, PAGE, null, &mut count, &mut granularity),
                WATCH_FAILED
            );
        }
        assert_eq!(
            alloc(plain, PAGE, MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE),
            0
        );
        assert_eq!(
            alloc(0, PAGE, MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE),
            0
        );
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
        assert_eq!(free(plain, 0, MEM_RELEASE), 1);
        assert_eq!(
            alloc(at, GRANULARITY, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE),
            at
        );
        assert_eq!(watched(at, PAGE, 0, 4), None);
        assert_eq!(free(at, 0, MEM_RELEASE), 1);
    }

    fn protect(at: usize, len: usize, prot: u32) -> (BOOL, u32) {
        let mut old = 0;
        // SAFETY: test-owned memory, no references into it.
        let ok = unsafe { VirtualProtect(at as *const c_void, len, prot, &mut old) };
        (ok, old)
    }

    #[test]
    fn reset_keeps_pages_as_they_are_inside_one_reservation() {
        let _serial = serial();
        let base = alloc(0, GRANULARITY, MEM_RESERVE, PAGE_NOACCESS);
        assert_ne!(base, 0);
        assert_eq!(alloc(base, PAGE, MEM_COMMIT, PAGE_READWRITE), base);
        let byte = (base + 9) as *mut u8;
        // SAFETY: just committed read-write.
        unsafe { byte.write_volatile(0x55) };
        assert_eq!(alloc(base + 9, 10, MEM_RESET, PAGE_NOACCESS), base);
        let info = query(base);
        assert_eq!(
            (info.State, info.Protect, info.RegionSize),
            (MEM_COMMIT, PAGE_READWRITE, PAGE)
        );
        // SAFETY: still committed read-write.
        assert_eq!(unsafe { byte.read_volatile() }, 0x55);
        assert_eq!(alloc(base, PAGE, MEM_RESET_UNDO, PAGE_NOACCESS), base);
        assert_eq!(alloc(base, PAGE, MEM_RESET | MEM_TOP_DOWN, 0), base);
        assert_eq!(
            alloc(base + PAGE, PAGE, MEM_RESET, PAGE_NOACCESS),
            base + PAGE
        );
        let after = query(base + PAGE);
        assert_eq!(
            (after.State, after.RegionSize),
            (MEM_RESERVE, GRANULARITY - PAGE)
        );
        let last = base + GRANULARITY - PAGE;
        assert_eq!(alloc(last, 2 * PAGE, MEM_RESET, PAGE_NOACCESS), 0);
        assert_eq!(alloc(last, 2 * PAGE, MEM_RESET_UNDO, PAGE_NOACCESS), 0);
        assert_eq!(alloc(0, PAGE, MEM_RESET, PAGE_NOACCESS), 0);
        assert_eq!(alloc(base, PAGE, MEM_RESET | MEM_COMMIT, PAGE_READWRITE), 0);
        assert_eq!(alloc(base, PAGE, MEM_RESET | MEM_RESET_UNDO, 0), 0);
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
        assert_eq!(alloc(base, PAGE, MEM_RESET, PAGE_NOACCESS), 0);
    }

    #[test]
    fn an_image_reads_as_mem_image_and_plain_reservations_as_private() {
        let _serial = serial();
        let k = GRANULARITY;
        let len = 64 * k;
        let lo = quiet_range(len);
        mem::hold(lo..lo + len).unwrap();
        let base = mem::reserve(Place::At(lo + 2 * k), 2 * k, k, Owner::Image).unwrap();
        assert_eq!(base, lo + 2 * k);
        let image = |at| {
            let info = query(at);
            (
                info.AllocationBase as usize,
                info.BaseAddress as usize,
                info.RegionSize,
                info.State,
                info.Protect,
                info.AllocationProtect,
                info.Type,
            )
        };
        assert_eq!(
            image(base + k + 9),
            (
                base,
                base + k,
                k,
                MEM_RESERVE,
                0,
                PAGE_EXECUTE_WRITECOPY,
                MEM_IMAGE
            )
        );
        mem::commit(base, 2 * k, Access::ReadWrite).unwrap();
        assert_eq!(
            protect(base + k, PAGE, PAGE_EXECUTE_READ),
            (1, PAGE_READWRITE)
        );
        assert!(write_faults(base + k));
        assert_eq!(
            image(base + k + 9),
            (
                base,
                base + k,
                PAGE,
                MEM_COMMIT,
                PAGE_EXECUTE_READ,
                PAGE_EXECUTE_WRITECOPY,
                MEM_IMAGE
            )
        );
        assert_eq!(query(base).Type, MEM_IMAGE);
        assert_eq!(free(base, k, PRESERVE), 0);
        assert_eq!(free(base, 2 * k, PRESERVE), 0);
        assert_eq!(alloc(base, 2 * k, REPLACE, PAGE_READWRITE), 0);
        set_errno(0);
        assert_eq!(alloc(base, k, MEM_RESERVE, PAGE_NOACCESS), 0);
        assert_eq!(errno(), libc::EEXIST);
        assert_eq!(query(base).Type, MEM_IMAGE);
        let plain = alloc(lo + 5 * k, k, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert_eq!(plain, lo + 5 * k);
        let info = query(plain);
        assert_eq!(
            (info.Type, info.AllocationProtect, info.State),
            (MEM_PRIVATE, PAGE_NOACCESS, MEM_COMMIT)
        );
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
        let gone = query(base);
        assert_eq!((gone.State, gone.Type), (MEM_FREE, 0));
        assert_eq!(free(plain, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn the_title_reprotects_a_store_s_pages_but_cannot_decommit_them() {
        let _serial = serial();
        let base = alloc(0, GRANULARITY, PLACEHOLDER, PAGE_NOACCESS);
        assert_ne!(base, 0);
        let pages = mem::ram(2 * PAGE, false).unwrap();
        mem::map(base, 2 * PAGE, pages, 0, Access::ReadWrite).unwrap();
        let byte = (base + PAGE + 1) as *mut u8;
        // SAFETY: the driver's pages, read-write.
        unsafe { byte.write_volatile(7) };
        assert_eq!(alloc(base, 2 * PAGE, MEM_COMMIT, PAGE_READONLY), base);
        assert!(write_faults(base + PAGE));
        assert_eq!(query(base).Protect, PAGE_READONLY);
        assert_eq!(protect(base, 2 * PAGE, PAGE_READWRITE), (1, PAGE_READONLY));
        assert!(!write_faults(base + PAGE));
        // SAFETY: as above.
        assert_eq!(unsafe { byte.read_volatile() }, 7);
        assert_eq!(alloc(base, 3 * PAGE, MEM_COMMIT, PAGE_READWRITE), 0);
        assert_eq!(free(base, PAGE, MEM_DECOMMIT), 0);
        assert_eq!(query(base).State, MEM_COMMIT);
        // SAFETY: as above.
        assert_eq!(unsafe { byte.read_volatile() }, 7);
        assert_eq!(free(base, 0, MEM_RELEASE), 0);
        mem::unmap(base, 2 * PAGE).unwrap();
        mem::close(pages).unwrap();
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn placeholders_carved_from_a_hold_stay_placeholders() {
        let _serial = serial();
        let k = GRANULARITY;
        let len = 64 * k;
        let lo = quiet_range(len);
        mem::hold(lo..lo + len).unwrap();
        let held = || {
            let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
            maps.lines().any(|line| {
                let range = line.split_whitespace().next().unwrap();
                let (start, end) = range.split_once('-').unwrap();
                let start = usize::from_str_radix(start, 16).unwrap();
                let end = usize::from_str_radix(end, 16).unwrap();
                start <= lo && end >= lo + len
            })
        };
        let mut requirement = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: lo as *mut c_void,
            HighestEndingAddress: (lo + len - 1) as *mut c_void,
            Alignment: 0,
        };
        let mut parameter = requirements(&mut requirement);
        let at = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                3 * k,
                PLACEHOLDER,
                PAGE_NOACCESS,
                &mut parameter,
                1,
            )
        } as usize;
        assert!(at >= lo && at + 3 * k <= lo + len, "{at:#x}");
        assert_eq!(alloc(at, PAGE, MEM_COMMIT, PAGE_READWRITE), 0);
        assert_eq!(free(at + k, k, PRESERVE), 1);
        assert_eq!(query(at + k).AllocationBase as usize, at + k);
        assert!(held(), "a split made a system call");
        assert_eq!(alloc(at + k, k, REPLACE | MEM_COMMIT, PAGE_READWRITE), at + k);
        unsafe { std::ptr::write_volatile((at + k + 7) as *mut u8, 5) };
        assert!(write_faults(at));
        for part in [at, at + k, at + 2 * k] {
            assert_eq!(free(part, 0, MEM_RELEASE), 1);
        }
        assert_eq!(query(at).State, MEM_FREE);
        assert!(write_faults(at + k + 7));
        assert_eq!(alloc(at + k, k, MEM_RESERVE, PAGE_NOACCESS), at + k);
        assert_eq!(free(at + k, 0, MEM_RELEASE), 1);
    }

    #[test]
    fn a_store_s_pages_in_a_placeholder_follow_split_and_coalesce() {
        let _serial = serial();
        let k = GRANULARITY;
        let base = alloc(0, 2 * k, PLACEHOLDER, PAGE_NOACCESS);
        assert_ne!(base, 0);
        let pages = mem::ram(4 * PAGE, false).unwrap();
        mem::map(base + k - 2 * PAGE, 4 * PAGE, pages, 0, Access::ReadWrite).unwrap();
        assert_eq!(alloc(base, PAGE, MEM_COMMIT, PAGE_READWRITE), 0);
        assert_eq!(free(base, PAGE, MEM_DECOMMIT), 0);
        assert_eq!(alloc(base, 2 * k, REPLACE, PAGE_NOACCESS), 0);
        assert_eq!(free(base + k, k, PRESERVE), 1);
        let low = query(base + k - 2 * PAGE);
        let high = query(base + k);
        assert_eq!(
            (low.AllocationBase as usize, low.RegionSize, low.State),
            (base, 2 * PAGE, MEM_COMMIT)
        );
        assert_eq!(
            (high.AllocationBase as usize, high.RegionSize, high.State),
            (base + k, 2 * PAGE, MEM_COMMIT)
        );
        assert_eq!(free(base, 2 * k, COALESCE), 1);
        let joined = query(base + k - 2 * PAGE);
        assert_eq!((joined.AllocationBase as usize, joined.RegionSize), (base, 4 * PAGE));
        assert_eq!(query(base + k + 2 * PAGE).RegionSize, k - 2 * PAGE);
        mem::unmap(base, 2 * k).unwrap();
        assert_eq!(free(base + k, k, PRESERVE), 1);
        assert_eq!(alloc(base + k, k, REPLACE, PAGE_NOACCESS), base + k);
        mem::map(base + k, PAGE, pages, 0, Access::ReadWrite).unwrap();
        assert_eq!(free(base + k, k, PRESERVE), 0);
        mem::unmap(base + k, PAGE).unwrap();
        assert_eq!(free(base + k, k, PRESERVE), 1);
        assert_eq!(free(base, 2 * k, COALESCE), 1);
        assert_eq!(query(base).RegionSize, 2 * k);
        mem::close(pages).unwrap();
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
    }

    fn is_local(p: *mut c_void) -> bool {
        LOCAL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(p as usize))
    }

    #[test]
    fn local_free_takes_back_local_alloc_blocks_only() {
        use crate::thread::{last_error, set_last_error};
        let p = local_alloc(64, true);
        assert!(!p.is_null());
        assert!(is_local(p));
        // SAFETY: 64 zeroed bytes just allocated.
        let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, 64) };
        assert!(bytes.iter().all(|&b| b == 0));
        // SAFETY: our block, not used after.
        assert!(unsafe { exports::LocalFree(p) }.is_null());
        assert!(!is_local(p));
        set_last_error(0);
        // SAFETY: not ours, so nothing is freed.
        assert_eq!(unsafe { exports::LocalFree(p) }, p);
        assert_eq!(last_error(), 6);
        let mut on_stack = 0u64;
        let foreign = &mut on_stack as *mut u64 as *mut c_void;
        set_last_error(0);
        // SAFETY: as above.
        assert_eq!(unsafe { exports::GlobalFree(foreign) }, foreign);
        assert_eq!(last_error(), 6);
        // SAFETY: null is a no-op.
        assert!(unsafe { exports::LocalFree(std::ptr::null_mut()) }.is_null());

        let q = local_alloc(0, false);
        assert!(is_local(q));
        // SAFETY: our block.
        assert!(unsafe { exports::GlobalFree(q) }.is_null());
        assert!(!is_local(q));
    }

    #[test]
    fn virtual_query_ex_answers_for_this_process_only() {
        use crate::thread::{last_error, set_last_error};
        let _serial = serial();
        let base = alloc(0, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert_ne!(base, 0);
        let len = size_of::<MEMORY_BASIC_INFORMATION>();
        let query_ex = |process: usize, len: usize| {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            set_last_error(0);
            // SAFETY: a local buffer, at least `len` bytes when it is used.
            let n = unsafe {
                exports::VirtualQueryEx(process as HANDLE, base as *const c_void, &mut info, len)
            };
            (n, last_error(), info)
        };
        let (n, _, info) = query_ex(usize::MAX, len);
        assert_eq!(n, len);
        let own = query(base);
        assert_eq!(info.BaseAddress as usize, base);
        assert_eq!(info.AllocationBase, own.AllocationBase);
        assert_eq!((info.RegionSize, info.State), (2 * PAGE, MEM_COMMIT));
        assert_eq!((info.Protect, info.Type), (PAGE_READWRITE, MEM_PRIVATE));

        for other in [0, 0x1234] {
            let (n, error, info) = query_ex(other, len);
            assert_eq!((n, error), (0, 6), "{other:#x}");
            assert!(info.BaseAddress.is_null());
        }
        assert_eq!(query_ex(usize::MAX, len - 1).0, 0);
        assert_eq!(query_ex(usize::MAX, len - 1).1, 24);
        assert_eq!(free(base, 0, MEM_RELEASE), 1);
    }
}
