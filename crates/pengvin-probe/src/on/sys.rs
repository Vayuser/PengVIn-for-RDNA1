use std::ffi::{c_char, c_int, c_long, c_void};

pub(crate) const PROT_READ: c_int = 1;
pub(crate) const PROT_WRITE: c_int = 2;
pub(crate) const PROT_EXEC: c_int = 4;
pub(crate) const MAP_SHARED: c_int = 1;
pub(crate) const MAP_PRIVATE: c_int = 2;
pub(crate) const MAP_ANONYMOUS: c_int = 0x20;
pub(crate) const MAP_NORESERVE: c_int = 0x4000;
pub(crate) const MAP_FIXED_NOREPLACE: c_int = 0x10_0000;
pub(crate) const MAP_FAILED: *mut c_void = !0usize as *mut c_void;
pub(crate) const MFD_CLOEXEC: u32 = 1;
pub(crate) const SYS_GETTID: c_long = 186;
pub(crate) const SYS_FUTEX: c_long = 202;
pub(crate) const FUTEX_WAIT: c_int = 0;
pub(crate) const FUTEX_WAKE: c_int = 1;

unsafe extern "C" {
    pub(crate) fn mmap(at: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
    pub(crate) fn munmap(at: *mut c_void, len: usize) -> c_int;
    pub(crate) fn mprotect(at: *mut c_void, len: usize, prot: c_int) -> c_int;
    pub(crate) fn memfd_create(name: *const c_char, flags: u32) -> c_int;
    pub(crate) fn ftruncate(fd: c_int, len: i64) -> c_int;
    pub(crate) fn close(fd: c_int) -> c_int;
    pub(crate) fn syscall(number: c_long, ...) -> c_long;
}

pub(crate) fn gettid() -> u32 {
    unsafe { syscall(SYS_GETTID) as u32 }
}

pub(crate) fn error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}
