use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::{Mutex, OnceLock};

use super::thread::{attached, region};
use super::trampoline::{pvprobe_timed_sysv, pvprobe_timed_win64, pvprobe_tls_offset, pvprobe_where_offset};
use super::{emit, sys};
use crate::Boundary;
use crate::layout::{CALL, META, META_BOUNDARY, META_CODE, META_IMAGE, META_NAME, META_THUNKS, TALLIES, TALLY_AT, word};

const POOL: usize = 1 << 20;
const THUNK: usize = 48;
const STEP: usize = 16 << 20;
const REACH: usize = 1 << 30;
const NEVER_TIMED: [&str; 22] = [
    "setjmp",
    "longjmp",
    "unwind",
    "capturecontext",
    "restorecontext",
    "raiseexception",
    "cxxthrow",
    "framehandler",
    "specific_handler",
    "exitthread",
    "exitprocess",
    "terminatethread",
    "terminateprocess",
    "abort",
    "exit",
    "chkstk",
    "alloca",
    "fiber",
    "capturestackbacktrace",
    "lookupfunctionentry",
    "invoke_watson",
    "purecall",
];

struct Pool {
    write: *mut u8,
    exec: usize,
    used: usize,
    tls: i32,
    origin: i32,
    expand: Vec<String>,
    made: HashMap<(u8, usize, String), usize>,
    targets: HashMap<usize, usize>,
    code: Vec<(usize, usize)>,
    data: std::collections::HashSet<usize>,
}

unsafe impl Send for Pool {}

static POOL_STATE: OnceLock<Mutex<Pool>> = OnceLock::new();
fn near(fd: i32) -> *mut c_void {
    let home = (pvprobe_timed_win64 as *const () as usize) & !0xfff;
    let prot = sys::PROT_READ | sys::PROT_EXEC;
    for step in 1..=REACH / STEP {
        for at in [home.checked_add(step * STEP), home.checked_sub(step * STEP)].into_iter().flatten() {
            let flags = sys::MAP_SHARED | sys::MAP_FIXED_NOREPLACE;
            let got = unsafe { sys::mmap(at as *mut c_void, POOL, prot, flags, fd, 0) };
            if got as usize == at {
                return got;
            }
            if got != sys::MAP_FAILED {
                unsafe { sys::munmap(got, POOL) };
            }
        }
    }
    unsafe { sys::mmap(std::ptr::null_mut(), POOL, prot, sys::MAP_SHARED, fd, 0) }
}

pub(crate) fn start(expand: Vec<String>) -> Result<(), String> {
    unsafe {
        let fd = sys::memfd_create(c"pengvin-thunks".as_ptr(), sys::MFD_CLOEXEC);
        if fd < 0 {
            return Err(sys::error("memfd_create"));
        }
        if sys::ftruncate(fd, POOL as i64) != 0 {
            return Err(sys::error("sizing the thunk memory"));
        }
        let write = sys::mmap(std::ptr::null_mut(), POOL, sys::PROT_READ | sys::PROT_WRITE, sys::MAP_SHARED, fd, 0);
        let exec = near(fd);
        sys::close(fd);
        if write == sys::MAP_FAILED || exec == sys::MAP_FAILED {
            return Err(sys::error("mapping the thunk memory"));
        }
        let tls = i32::try_from(pvprobe_tls_offset()).map_err(|_| "the probe's thread slot is out of reach".to_owned())?;
        let origin = i32::try_from(pvprobe_where_offset()).map_err(|_| "the probe's thread slot is out of reach".to_owned())?;
        let mut start = [0u8; 16];
        start[..8].copy_from_slice(&(exec as u64).to_le_bytes());
        start[8..].copy_from_slice(&(POOL as u64).to_le_bytes());
        meta(META_THUNKS, &[&start]);
        let pool = Pool {
            write: write.cast(),
            exec: exec as usize,
            used: 0,
            tls,
            origin,
            expand: expand.into_iter().map(|pattern| pattern.to_ascii_lowercase()).collect(),
            made: HashMap::new(),
            targets: HashMap::new(),
            code: Vec::new(),
            data: std::collections::HashSet::new(),
        };
        let _ = POOL_STATE.set(Mutex::new(pool));
    }
    Ok(())
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|skip| glob(rest, &text[skip..])),
        Some((first, rest)) => text.first() == Some(first) && glob(rest, &text[1..]),
    }
}

fn executable(pool: &mut Pool, at: usize) -> bool {
    let holds = |code: &[(usize, usize)]| code.iter().any(|&(start, end)| start <= at && at < end);
    if holds(&pool.code) {
        return true;
    }
    if pool.data.contains(&at) {
        return false;
    }
    pool.code = std::fs::read_to_string("/proc/self/maps")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let (start, end) = fields.next()?.split_once('-')?;
            fields.next()?.contains('x').then_some(())?;
            Some((usize::from_str_radix(start, 16).ok()?, usize::from_str_radix(end, 16).ok()?))
        })
        .collect();
    let found = holds(&pool.code);
    if !found {
        pool.data.insert(at);
    }
    found
}

fn jump(code: &mut Vec<u8>, from: usize, to: usize) {
    let next = from + code.len() + 5;
    match i32::try_from(to as i64 - next as i64) {
        Ok(near) => {
            code.push(0xE9);
            code.extend_from_slice(&near.to_le_bytes());
        }
        Err(_) => {
            code.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
            code.extend_from_slice(&(to as u64).to_le_bytes());
        }
    }
}

fn make(pool: &mut Pool, kind: Boundary, target: usize, slot: u32, timed: bool) -> Option<usize> {
    if pool.used + THUNK > POOL {
        return None;
    }
    let at = pool.exec + pool.used;
    let mut code = Vec::with_capacity(THUNK);
    match kind {
        Boundary::Vulkan => {
            code.extend_from_slice(&[0x4C, 0x8B, 0x1C, 0x24, 0x64, 0x4C, 0x89, 0x1C, 0x25]);
            code.extend_from_slice(&pool.origin.to_le_bytes());
        }
        Boundary::Import | Boundary::D3d12x => {
            code.extend_from_slice(&[0x64, 0xC7, 0x04, 0x25]);
            code.extend_from_slice(&(pool.origin + 8).to_le_bytes());
            code.extend_from_slice(&(slot + 1).to_le_bytes());
        }
        Boundary::Library => {}
    }
    if timed {
        let common = match kind {
            Boundary::Vulkan => pvprobe_timed_sysv as *const () as usize,
            Boundary::Import | Boundary::D3d12x | Boundary::Library => pvprobe_timed_win64 as *const () as usize,
        };
        code.extend_from_slice(&[0x49, 0xBA]);
        code.extend_from_slice(&word(CALL, slot, 1).to_le_bytes());
        code.extend_from_slice(&[0x49, 0xBB]);
        code.extend_from_slice(&(target as u64).to_le_bytes());
        jump(&mut code, at, common);
    } else {
        code.extend_from_slice(&[0x64, 0x4C, 0x8B, 0x1C, 0x25]);
        code.extend_from_slice(&pool.tls.to_le_bytes());
        code.extend_from_slice(&[0x49, 0xFF, 0x83]);
        code.extend_from_slice(&((TALLY_AT + slot as usize * 16) as i32).to_le_bytes());
        jump(&mut code, at, target);
    }
    if code.len() > THUNK {
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), pool.write.add(pool.used), code.len()) };
    pool.used += THUNK;
    Some(at)
}

pub fn wrap(kind: Boundary, name: &str, target: usize) -> usize {
    if target == 0 {
        return target;
    }
    let (Some(region), Some(pool)) = (region(), POOL_STATE.get()) else {
        return target;
    };
    let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
    if (pool.exec..pool.exec + POOL).contains(&target) || !executable(&mut pool, target) {
        return target;
    }
    let key = (kind as u8, target, name.to_owned());
    if let Some(&made) = pool.made.get(&key) {
        return made;
    }
    let control = region.control();
    let slot = control.slots.fetch_add(1, AcqRel);
    if slot as usize >= TALLIES {
        control.slots.store(TALLIES as u32, Release);
        return target;
    }
    let lower = name.to_ascii_lowercase();
    let timed = pool.expand.iter().any(|pattern| glob(pattern.as_bytes(), lower.as_bytes()))
        && !NEVER_TIMED.iter().any(|never| lower.contains(never));
    let Some(thunk) = make(&mut pool, kind, target, slot, timed) else {
        return target;
    };
    let mut head = [0u8; 16];
    head[..4].copy_from_slice(&slot.to_le_bytes());
    head[4] = kind as u8;
    head[5] = u8::from(timed);
    head[8..].copy_from_slice(&(target as u64).to_le_bytes());
    meta(META_BOUNDARY, &[&head, name.as_bytes()]);
    pool.made.insert(key, thunk);
    pool.targets.insert(thunk, target);
    thunk
}

pub fn target(address: usize) -> usize {
    let Some(pool) = POOL_STATE.get() else {
        return address;
    };
    let pool = pool.lock().unwrap_or_else(|e| e.into_inner());
    pool.targets.get(&address).copied().unwrap_or(address)
}

/// # Safety
///
/// `table` is valid to read and write for `len` slots for the whole process, each slot the
/// address of a function of the title-facing ABI, and nothing else reads or writes the slots or
/// changes their pages' protection during the call.
pub unsafe fn wrap_table(
    kind: Boundary,
    label: &str,
    table: *const *const (),
    len: usize,
    namer: &dyn Fn(usize) -> Option<String>,
) {
    if region().is_none() || POOL_STATE.get().is_none() || len == 0 {
        return;
    }
    let start = table as usize & !0xfff;
    let span = (table as usize + len * 8).next_multiple_of(4096) - start;
    unsafe {
        if sys::mprotect(start as *mut c_void, span, sys::PROT_READ | sys::PROT_WRITE) != 0 {
            return;
        }
        let slots = std::slice::from_raw_parts_mut(table.cast_mut().cast::<usize>(), len);
        for (index, slot) in slots.iter_mut().enumerate() {
            let name = namer(*slot).unwrap_or_else(|| format!("{label}[{index}]"));
            *slot = wrap(kind, &name, *slot);
        }
        sys::mprotect(start as *mut c_void, span, sys::PROT_READ);
    }
}

pub fn image(base: usize, size: usize, path: &str) {
    let mut head = [0u8; 16];
    head[..8].copy_from_slice(&(base as u64).to_le_bytes());
    head[8..].copy_from_slice(&(size as u64).to_le_bytes());
    meta(META_IMAGE, &[&head, path.as_bytes()]);
}

pub fn code(base: usize, size: usize, site: usize, what: &str) {
    if !attached() {
        return;
    }
    let mut head = [0u8; 24];
    head[..8].copy_from_slice(&(base as u64).to_le_bytes());
    head[8..16].copy_from_slice(&(size as u64).to_le_bytes());
    head[16..].copy_from_slice(&(site as u64).to_le_bytes());
    meta(META_CODE, &[&head, what.as_bytes()]);
}

pub fn name(space: u32, id: u64, text: &str) {
    if !attached() {
        return;
    }
    let mut head = [0u8; 16];
    head[..4].copy_from_slice(&space.to_le_bytes());
    head[8..].copy_from_slice(&id.to_le_bytes());
    meta(META_NAME, &[&head, text.as_bytes()]);
}

pub fn context(key: &str, value: &str) {
    let id = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    name(crate::NAME_CONTEXT, id, &format!("{key}={value}"));
}

fn meta(kind: u32, parts: &[&[u8]]) {
    let Some(region) = region() else {
        return;
    };
    let control = region.control();
    let len: usize = 8 + parts.iter().map(|part| part.len()).sum::<usize>();
    let padded = len.next_multiple_of(8);
    while control.meta_lock.compare_exchange_weak(0, 1, Acquire, Relaxed).is_err() {
        std::thread::yield_now();
    }
    let at = control.meta_len.load(Relaxed) as usize;
    if at + padded > META {
        control.meta_lost.fetch_add(1, Relaxed);
    } else {
        unsafe {
            let mut to = region.meta_at(at);
            to.cast::<u32>().write(len as u32);
            to.add(4).cast::<u32>().write(kind);
            to = to.add(8);
            for part in parts {
                std::ptr::copy_nonoverlapping(part.as_ptr(), to, part.len());
                to = to.add(part.len());
            }
        }
        control.meta_len.store((at + padded) as u64, Release);
    }
    control.meta_lock.store(0, Release);
}

extern "C" fn nothing() {}

pub(crate) fn calibrate(rounds: u64, rewind: &dyn Fn()) -> u64 {
    let Some(pool) = POOL_STATE.get() else {
        return 0;
    };
    let thunk = {
        let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
        make(
            &mut pool,
            Boundary::Vulkan,
            nothing as *const () as usize,
            0,
            true,
        )
    };
    let Some(thunk) = thunk else {
        return 0;
    };
    let through: extern "C" fn() = unsafe { std::mem::transmute(thunk) };
    let direct: extern "C" fn() = std::hint::black_box(nothing);
    let best = |call: extern "C" fn()| {
        (0..5)
            .map(|_| {
                rewind();
                let began = emit::now();
                for _ in 0..rounds {
                    call();
                }
                emit::now().wrapping_sub(began) / rounds
            })
            .min()
            .unwrap_or(0)
    };
    best(through).saturating_sub(best(direct))
}
