#![allow(unsafe_code, non_snake_case)]

use std::ffi::c_void;
use std::path::PathBuf;

pub unsafe fn GetSystemMetrics(i: i32) -> i32 {
    let (w, h) = pengvin_win32::window::screen_size().unwrap_or((1920, 1080));
    match i {
        0 => w as i32,
        1 => h as i32,
        _ => 0,
    }
}

pub unsafe fn VirtualAlloc(addr: *mut c_void, size: usize, _ty: u32, protect: u32) -> *mut c_void {
    use pengvin_linux::mem::{Access, Owner, Place};
    let access = match protect {
        0x40 => Access::ReadWriteExecute,
        0x20 => Access::ReadExecute,
        0x04 => Access::ReadWrite,
        0x02 => Access::Read,
        _ => Access::ReadWriteExecute,
    };
    let page = 0x1000usize;
    let commit_len = (size + page - 1) & !(page - 1);
    let gran = 0x10000usize;
    let reserve_len = (commit_len + gran - 1) & !(gran - 1);
    let place = if addr.is_null() {
        Place::Anywhere
    } else {
        Place::At((addr as usize) & !(gran - 1))
    };
    if let Ok(base) = pengvin_linux::mem::reserve(place, reserve_len, gran, Owner::Ours) {
        if pengvin_linux::mem::commit(base, commit_len, access).is_ok() {
            return base as *mut c_void;
        }
        let _ = pengvin_linux::mem::release(base);
    }
    let prot = access.bits();
    let mut flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    if !addr.is_null() {
        flags |= libc::MAP_FIXED_NOREPLACE;
    }
    let p = unsafe { libc::mmap(addr, commit_len, prot, flags, -1, 0) };
    if p == libc::MAP_FAILED {
        std::ptr::null_mut()
    } else {
        p
    }
}

pub unsafe fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32 {
    let page = 0x1000usize;
    let start = (addr as usize) & !(page - 1);
    let end = ((addr as usize) + size + page - 1) & !(page - 1);
    let prot = match new {
        0x40 => libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        0x20 => libc::PROT_READ | libc::PROT_EXEC,
        0x04 => libc::PROT_READ | libc::PROT_WRITE,
        0x02 => libc::PROT_READ,
        _ => libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
    };
    if !old.is_null() {
        unsafe { *old = if new == 0x40 { 0x20 } else { 0x04 } };
    }
    let rc = unsafe { libc::mprotect(start as *mut c_void, end - start, prot) };
    if rc == 0 { 1 } else { 0 }
}

pub unsafe fn FlushInstructionCache(_proc: *mut c_void, _base: *const c_void, _size: usize) -> i32 {
    1
}

pub unsafe fn GetCurrentProcess() -> *mut c_void {
    std::ptr::null_mut()
}

pub fn peek(addr: usize, n: usize) -> Option<Vec<u8>> {
    use std::sync::OnceLock;
    use pengvin_probe::Mutex;
    if addr < 0x10000 || n == 0 {
        return None;
    }
    // A self-pipe (`write` + `read`), not `process_vm_readv`: that returns `EFAULT` on `VM_PFNMAP` (`um-layer`) title heap pages,
    // whereas `copy_from_user` reads every readable VMA and returns `EFAULT` on unmapped pages.
    static PIPE: OnceLock<Mutex<(i32, i32)>> = OnceLock::new();
    let mu = PIPE.get_or_init(|| {
        let mut fds = [-1i32; 2];
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if rc == 0 {
            Mutex::new((fds[0], fds[1]))
        } else {
            Mutex::new((-1, -1))
        }
    });
    let Ok(guard) = mu.lock() else { return None };
    let (rd, wr) = *guard;
    if rd < 0 || wr < 0 {
        return None;
    }
    let mut out = vec![0u8; n];
    let mut off = 0usize;
    while off < n {
        let chunk = (n - off).min(4096);
        let written = unsafe { libc::write(wr, (addr + off) as *const c_void, chunk) };
        if written <= 0 {
            return None;
        }
        let w = written as usize;
        let got = unsafe { libc::read(rd, out[off..off + w].as_mut_ptr() as *mut c_void, w) };
        if got as usize != w {
            return None;
        }
        off += w;
    }
    Some(out)
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default()
}
